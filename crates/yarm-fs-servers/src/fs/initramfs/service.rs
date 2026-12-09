// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

use super::super::common::service::FsService;
use super::super::common::vfs_ipc::VfsError;
use super::super::common::vfs_ipc::{
    ReadWriteRequest, openat_inline_message, read_message, statx_inline_message, write_message,
};
use super::archive::{
    INITRAMFS_BOOT_MARKER_PATH, INITRAMFS_DRIVER_MANAGER_PATH, InitramfsBackend, InitramfsMetrics,
};
use super::install_boot_initrd_bytes;
use yarm_ipc_abi::vfs_abi::{
    ReadWriteArgs, VFS_OP_CLOSE, VFS_OP_FILE_GRANT_RO, VFS_OP_READ, VFS_STATUS_ERR_BACKEND,
    VFS_STATUS_ERR_BAD_FD, VFS_STATUS_ERR_CODEC, VFS_STATUS_ERR_UNSUPPORTED, VfsCompletion,
};
use yarm_srv_common::cpio::CpioArchive;
use yarm_srv_common::service_loop::run_typed_request_loop;
use yarm_srv_common::vfs_core::VfsBackend;
use yarm_srv_common::vfs_reply::VfsReply;
use yarm_user_rt::ipc::Message;

pub type InitramfsService = FsService<InitramfsBackend>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InitramfsBackendSource {
    Cpio,
    Placeholder,
}

fn build_runtime_backend() -> (InitramfsBackend, InitramfsBackendSource, usize) {
    // Primary path: kernel mapped boot initrd read-only into our address space
    // at startup, passing the user VA and length via startup slots 15 and 16.
    let ctx = yarm_user_rt::runtime::startup_context();
    yarm_user_rt::user_log!(
        "INITRAMFS_STARTUP_ARGS initrd_ptr={} initrd_len={}",
        ctx.initrd_ptr.unwrap_or(0),
        ctx.initrd_len.unwrap_or(0)
    );
    if let (Some(initrd_ptr), Some(initrd_len)) = (ctx.initrd_ptr, ctx.initrd_len) {
        if initrd_len > 0 && initrd_len < (256 * 1024 * 1024) {
            yarm_user_rt::user_log!(
                "INITRAMFS_STARTUP_INITRD source=ro-mem ptr=0x{:x} len={}",
                initrd_ptr,
                initrd_len
            );
            // SAFETY: The kernel mapped this physical memory as read-only into our
            // address space at startup (startup slots 15/16). The mapping is permanent
            // for the lifetime of this process.
            let cpio: &'static [u8] = unsafe {
                core::slice::from_raw_parts(initrd_ptr as *const u8, initrd_len as usize)
            };
            // Populate global atomics so boot_initrd_bytes() works for other callers
            install_boot_initrd_bytes(cpio);
            let entries = CpioArchive::new(cpio)
                .entries()
                .flatten()
                .filter(|e| e.is_regular_file())
                .count();
            yarm_user_rt::user_log!(
                "INITRAMFS_CPIO_ENTRY_COUNT count={} cap={} truncated={}",
                entries,
                16,
                (entries > 16) as u8
            );
            if entries == 0 {
                let mut first6 = [0u8; 6];
                let first6_len = core::cmp::min(cpio.len(), first6.len());
                first6[..first6_len].copy_from_slice(&cpio[..first6_len]);
                yarm_user_rt::user_log!(
                    "INITRAMFS_CPIO_EMPTY len={} first6={:?}",
                    cpio.len(),
                    first6
                );
            }
            return (
                InitramfsBackend::from_cpio_newc_static(cpio),
                InitramfsBackendSource::Cpio,
                entries,
            );
        }
    }
    // No kernel-provided initrd mapping: fall back to placeholder.
    // This means VFS exec (image_id 7-9) will be unavailable.
    (
        InitramfsBackend::new(8192),
        InitramfsBackendSource::Placeholder,
        0,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitramfsLoopSummary {
    pub fd: u64,
    pub read_len: u64,
    pub statx_value: u64,
    pub write_allowed: bool,
    pub handled: usize,
    pub metrics: InitramfsMetrics,
}

fn decode_reply_u64(reply: Message) -> u64 {
    VfsReply::from_opcode_payload_checked(reply.opcode, reply.as_slice())
        .expect("decode vfs reply")
        .as_u64()
}

fn scripted_bootstrap_requests() -> Result<[Message; 1], VfsError> {
    Ok([openat_inline_message(0, INITRAMFS_BOOT_MARKER_PATH, 0, 0)?])
}

fn scripted_bootstrap_io(fd: u64) -> Result<[Message; 2], VfsError> {
    Ok([
        read_message(ReadWriteRequest {
            fd,
            buf_ptr: 0,
            len: 512,
        })?,
        statx_inline_message(0, INITRAMFS_BOOT_MARKER_PATH, 0, 0)?,
    ])
}

pub fn run_request_batch<const N: usize>(
    service: &mut InitramfsService,
    requests: [Message; N],
) -> Result<[Message; N], VfsError> {
    run_typed_request_loop(service, requests)
}

pub fn run_request_loop(service: &mut InitramfsService) -> Result<InitramfsLoopSummary, VfsError> {
    let open_reply = run_request_batch(service, scripted_bootstrap_requests()?)?[0];
    let fd = decode_reply_u64(open_reply);

    let io = run_request_batch(service, scripted_bootstrap_io(fd)?)?;
    let read_len = decode_reply_u64(io[0]);
    let statx_value = decode_reply_u64(io[1]);

    let write = write_message(ReadWriteRequest {
        fd,
        buf_ptr: 0,
        len: 1,
    })?;
    let write_allowed = service.handle(write).is_ok();

    Ok(InitramfsLoopSummary {
        fd,
        read_len,
        statx_value,
        write_allowed,
        handled: service.handled_count(),
        metrics: service.backend().metrics(),
    })
}

/// VFS-CORRECT1A: a FILE_GRANT_RO error completion (no capability).
fn grant_error_reply(reply_cap: u64, status: u32, fd: u64) {
    let (bytes, len) = VfsCompletion::err(VFS_OP_FILE_GRANT_RO, status, fd)
        .encode(&[])
        .expect("header");
    let reply = Message::with_header(0, 0, 0, None, &bytes[..len]).expect("completion");
    // SAFETY: reply_cap is the one-shot reply capability of the request being answered.
    if let Err(err) = unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &reply) } {
        yarm_user_rt::user_log!("INITRAMFS_REPLY_REFUSED err={:?}", err);
    }
}

pub fn run() {
    yarm_user_rt::user_log!("INITRAMFS_SRV_ENTRY");
    let (backend, backend_source, entries) = build_runtime_backend();
    let mut svc = InitramfsService::with_backend(backend);
    let driver_manager_size = svc
        .backend_mut()
        .statx_path(INITRAMFS_DRIVER_MANAGER_PATH)
        .unwrap_or(0);
    match backend_source {
        InitramfsBackendSource::Cpio => {
            yarm_user_rt::user_log!(
                "INITRAMFS_BACKEND_SOURCE source=cpio entries={} driver_manager_size={}",
                entries,
                driver_manager_size
            );
        }
        InitramfsBackendSource::Placeholder => {
            yarm_user_rt::user_log!(
                "INITRAMFS_BACKEND_SOURCE source=placeholder reason=missing_boot_initrd driver_manager_size={}",
                driver_manager_size
            );
            yarm_user_rt::user_log!(
                "INITRAMFS_RUNTIME_LIMITATION missing_real_cpio=true vfs_exec_unavailable=true"
            );
        }
    }
    let summary = run_request_loop(&mut svc).expect("initramfs loop");

    yarm_user_rt::user_log!(
        "initramfs.srv request-loop ready: fd={}, read_len={}, statx={}, write_allowed={}, handled={}, opens={}, reads={}, statx_calls={}, errors={}",
        summary.fd,
        summary.read_len,
        summary.statx_value,
        summary.write_allowed,
        summary.handled,
        summary.metrics.open_count,
        summary.metrics.read_count,
        summary.metrics.statx_count,
        summary.metrics.error_count
    );

    // Become a long-lived resident server. Never return from run().
    yarm_user_rt::user_log!("INITRAMFS_SRV_RESIDENT_WAIT_BEGIN");
    let ctx = yarm_user_rt::runtime::startup_context();
    if let Some(recv_cap) = ctx.process_manager_service_recv_ep {
        yarm_user_rt::user_log!("INITRAMFS_SRV_RECV_CAP cap={}", recv_cap);
        yarm_user_rt::user_log!("INITRAMFS_SRV_BLOCKING_RECV_LOOP");
        // VFS-LIFETIME1: grant slots whose release a queued transfer deferred, retried per request.
        let mut grant_releases: yarm_user_rt::grant_release::PendingReleases<8> =
            yarm_user_rt::grant_release::PendingReleases::new();
        // VFS-LIFETIME1: delivered grants, held until the handle they were made for is closed.
        let mut held_grants: yarm_user_rt::grant_release::HeldGrants<u64, 16> =
            yarm_user_rt::grant_release::HeldGrants::new();
        // VFS-LIFETIME1 witness: FILE_GRANT_ROs of the 300-byte fixture served so far. The first
        // is replied through a stale reply capability (hop 1 undelivered), the second echoes the
        // wrong fd (hop 1 delivered, rejected by VFS); every later one is ordinary.
        #[cfg(feature = "vfs-lifetime-witness")]
        let mut vl1_fixture_grants: u32 = 0;
        loop {
            // SAFETY: recv_cap is a kernel-provided startup receive endpoint.
            match unsafe { yarm_user_rt::syscall::ipc_recv_v2(recv_cap) } {
                Ok(Some(received)) => {
                    let msg = received.message;
                    let Some(reply_cap) = received.reply_cap else {
                        continue;
                    };
                    yarm_user_rt::user_log!(
                        "INITRAMFS_SRV_GOT_MSG opcode={} reply_cap={}",
                        msg.opcode,
                        reply_cap
                    );
                    if grant_releases.parked() != 0 {
                        let settled =
                            grant_releases.retry(yarm_user_rt::grant_release::relinquish_now);
                        yarm_user_rt::user_log!(
                            "INITRAMFS_GRANT_RELEASE_RETRY settled={} parked={}",
                            settled,
                            grant_releases.parked()
                        );
                    }
                    if msg.opcode == VFS_OP_READ {
                        let payload = msg.as_slice();
                        if let Ok(args) = ReadWriteArgs::decode(payload) {
                            yarm_user_rt::user_log!(
                                "INITRAMFS_READ fd={} requested={}",
                                args.fd,
                                args.len
                            );
                        }
                    }
                    // Stage 197A: the VFS bulk-read path was serviced by kernel syscall NR 27
                    // (InitramfsReadChunk), which is removed. PM now loads every late-service
                    // ELF via the mandatory MemoryObject zero-copy grant (VFS_OP_FILE_GRANT_RO),
                    // so this bulk opcode is no longer supported — reply with an error so any
                    // caller falls through to the grant path instead of a byte-copy.
                    if msg.opcode == yarm_ipc_abi::vfs_abi::VFS_OP_READ_BULK {
                        yarm_user_rt::user_log!(
                            "INITRAMFS_READ_BULK_UNSUPPORTED reason=nr27_removed_use_zc_grant"
                        );
                        if let Err(err) = unsafe {
                            yarm_user_rt::syscall::ipc_reply_settled(
                                reply_cap,
                                &yarm_user_rt::ipc::Message::new(1, &[]).expect("err msg"),
                            )
                        } {
                            yarm_user_rt::user_log!("INITRAMFS_REPLY_REFUSED err={:?}", err);
                        }
                    } else if msg.opcode == yarm_ipc_abi::vfs_abi::VFS_OP_FILE_GRANT_RO {
                        // Phase 3A: Caller requests a read-only MemoryObject cap for a CPIO file.
                        // This is the MANDATORY zero-copy ELF-load path (Stage 197A).
                        let payload = msg.as_slice();
                        match yarm_ipc_abi::vfs_abi::FileGrantRoArgs::decode(payload) {
                            Ok(args) => {
                                let cpio_name_opt = svc.backend().cpio_name_for_fd(args.fd);
                                match cpio_name_opt {
                                    Some(cpio_name) => {
                                        if cpio_name == b"sbin/crash_test_srv" {
                                            if let Some((size, offset, first4)) =
                                                svc.backend().cpio_debug_info_for_fd(args.fd)
                                            {
                                                yarm_user_rt::user_log!(
                                                    "INITRAMFS_LOOKUP_HIT path=sbin/crash_test_srv size={} offset={}",
                                                    size,
                                                    offset
                                                );
                                                yarm_user_rt::user_log!(
                                                    "INITRAMFS_READ_DONE path=sbin/crash_test_srv bytes={} first4=[{:02x} {:02x} {:02x} {:02x}]",
                                                    size,
                                                    first4[0],
                                                    first4[1],
                                                    first4[2],
                                                    first4[3]
                                                );
                                                if first4 == *b"\x7fELF" {
                                                    yarm_user_rt::user_log!(
                                                        "INITRAMFS_READ_ELF_MAGIC_OK path=sbin/crash_test_srv"
                                                    );
                                                }
                                            }
                                        }
                                        // Create InitramfsFileSlice MemoryObject via kernel syscall nr=28.
                                        // SAFETY: cpio_name is a static/long-lived byte slice from the CPIO archive.
                                        let result = unsafe {
                                            yarm_user_rt::syscall::create_initramfs_file_slice_mo(
                                                cpio_name, 0,
                                            )
                                        };
                                        match result {
                                            Ok((cap_id, file_len)) => {
                                                yarm_user_rt::user_log!(
                                                    "INITRAMFS_FILE_GRANT_RO_REPLY path={} len={} cap={}",
                                                    core::str::from_utf8(cpio_name)
                                                        .unwrap_or("<utf8err>"),
                                                    file_len,
                                                    cap_id
                                                );
                                                #[cfg(feature = "vfs-lifetime-witness")]
                                                let vl1_inject = if cpio_name == b"etc/vfs-fixture"
                                                {
                                                    vl1_fixture_grants += 1;
                                                    vl1_fixture_grants
                                                } else {
                                                    0
                                                };
                                                #[cfg(not(feature = "vfs-lifetime-witness"))]
                                                let vl1_inject = 0u32;
                                                let echo_fd = if vl1_inject == 2 {
                                                    args.fd.wrapping_add(1)
                                                } else {
                                                    args.fd
                                                };
                                                let target_reply_cap = if vl1_inject == 1 {
                                                    reply_cap.wrapping_add(1 << 16)
                                                } else {
                                                    reply_cap
                                                };
                                                // VFS-CORRECT1A: a payload completion (op, status,
                                                // file length, the request's fd) with the
                                                // transferred MemoryObject cap.
                                                let (reply_bytes, reply_len) = VfsCompletion::ok(
                                                    VFS_OP_FILE_GRANT_RO,
                                                    file_len,
                                                    echo_fd,
                                                )
                                                .encode(&[])
                                                .expect("header");
                                                let response = Message::with_header(
                                                    0,
                                                    0,
                                                    Message::FLAG_CAP_TRANSFER,
                                                    Some(cap_id as u64),
                                                    &reply_bytes[..reply_len],
                                                )
                                                .expect("completion fits one reply");
                                                let delivered = unsafe {
                                                    yarm_user_rt::syscall::ipc_reply_settled(
                                                        target_reply_cap,
                                                        &response,
                                                    )
                                                }
                                                .is_ok();
                                                // VFS-LIFETIME1: undelivered, this slot is the
                                                // only one and goes now, with its object. Delivered,
                                                // it is held until this handle is CLOSED: VFS's copy
                                                // derives from it and may still be in flight here,
                                                // and the close comes only after the client has its
                                                // own. A full table releases at once instead.
                                                let held = delivered
                                                    && held_grants.hold(args.fd, cap_id as u64);
                                                if held {
                                                    yarm_user_rt::user_log!(
                                                        "INITRAMFS_GRANT_HELD cap={} handle={} held={} inject={}",
                                                        cap_id,
                                                        args.fd,
                                                        held_grants.held(),
                                                        vl1_inject
                                                    );
                                                } else {
                                                    let step = grant_releases.release(
                                                        cap_id as u64,
                                                        yarm_user_rt::grant_release::relinquish_now,
                                                    );
                                                    yarm_user_rt::user_log!(
                                                        "INITRAMFS_GRANT_RELEASE cap={} why={} step={:?} inject={}",
                                                        cap_id,
                                                        if delivered {
                                                            "table_full"
                                                        } else {
                                                            "undelivered"
                                                        },
                                                        step,
                                                        vl1_inject
                                                    );
                                                }
                                                if vl1_inject == 1 {
                                                    // The injected reply went nowhere: VFS is
                                                    // still waiting, and is told the truth.
                                                    grant_error_reply(
                                                        reply_cap,
                                                        VFS_STATUS_ERR_BACKEND,
                                                        args.fd,
                                                    );
                                                }
                                            }
                                            Err(e) => {
                                                yarm_user_rt::user_log!(
                                                    "INITRAMFS_FILE_GRANT_RO_FAIL fd={} reason={:?}",
                                                    args.fd,
                                                    e
                                                );
                                                let status = match e {
                                                    yarm_user_rt::syscall::SyscallError::InvalidNumber => {
                                                        VFS_STATUS_ERR_UNSUPPORTED
                                                    }
                                                    _ => VFS_STATUS_ERR_BACKEND,
                                                };
                                                grant_error_reply(reply_cap, status, args.fd);
                                            }
                                        }
                                    }
                                    None => {
                                        yarm_user_rt::user_log!(
                                            "INITRAMFS_FILE_GRANT_RO_FAIL fd={} reason=bad_fd",
                                            args.fd
                                        );
                                        grant_error_reply(
                                            reply_cap,
                                            VFS_STATUS_ERR_BAD_FD,
                                            args.fd,
                                        );
                                    }
                                }
                            }
                            Err(_) => {
                                grant_error_reply(reply_cap, VFS_STATUS_ERR_CODEC, 0);
                            }
                        }
                    } else {
                        // VFS-LIFETIME1: a CLOSE ends every grant held for its handle.
                        let closing = (msg.opcode == VFS_OP_CLOSE)
                            .then(|| ReadWriteArgs::decode(msg.as_slice()).ok())
                            .flatten()
                            .map(|a| a.fd);
                        // VFS-CORRECT1A: router-forwarded operations are answered with a payload completion.
                        let response = svc.handle_completion(msg);
                        if let Err(err) = unsafe {
                            yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &response)
                        } {
                            yarm_user_rt::user_log!("INITRAMFS_REPLY_REFUSED err={:?}", err);
                        }
                        if let Some(handle) = closing {
                            held_grants.close(handle, |cap| {
                                let step = grant_releases
                                    .release(cap, yarm_user_rt::grant_release::relinquish_now);
                                yarm_user_rt::user_log!(
                                    "INITRAMFS_GRANT_RELEASE cap={} why=closed handle={} step={:?}",
                                    cap,
                                    handle,
                                    step
                                );
                            });
                        }
                    }
                }
                _ => {
                    let _ = yarm_user_rt::syscall::yield_now();
                }
            }
        }
    } else {
        yarm_user_rt::user_log!("INITRAMFS_SRV_NO_RECV_CAP_RESIDENT_YIELD");
        loop {
            let _ = yarm_user_rt::syscall::yield_now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::common::vfs_ipc::{
        CloseRequest, MountNamespacePolicy, MountRouter, close_message, openat_inline_message,
        read_message, statx_inline_message,
    };
    use super::super::super::common::vfs_service::VfsService;
    use super::super::super::devfs::{DEV_CONSOLE_PATH_PTR, DevFsBackend};
    use super::super::archive::{INITRAMFS_BOOT_MARKER_PATH, INITRAMFS_BOOT_MARKER_PATH_PTR};
    use super::*;
    use alloc::boxed::Box;
    use alloc::format;
    use alloc::vec;
    use alloc::vec::Vec;
    use yarm_ipc_abi::vfs_abi::{
        OpenAtInlinePath, ReadWriteArgs, StatxInlinePath, VFS_OP_OPENAT, VFS_OP_READ,
    };
    use yarm_srv_common::vfs_reply::VfsReply as DecodedReply;

    fn push_entry(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8]) {
        let namesz = name.len() + 1;
        let mut h = [0u8; 110];
        h[0..6].copy_from_slice(b"070701");
        h[14..22].copy_from_slice(format!("{mode:08x}").as_bytes());
        h[54..62].copy_from_slice(format!("{:08x}", data.len()).as_bytes());
        h[94..102].copy_from_slice(format!("{namesz:08x}").as_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }

    #[test]
    fn initramfs_is_read_only_with_metrics() {
        let mut svc = InitramfsService::with_backend(InitramfsBackend::new(4096));
        let summary = run_request_loop(&mut svc).expect("loop");
        assert!(!summary.write_allowed);
        assert_eq!(summary.fd, 10);
        assert_eq!(summary.read_len, 512);
        assert_eq!(summary.handled, 3);
        assert_eq!(summary.metrics.open_count, 1);
        assert_eq!(summary.metrics.read_count, 1);
        assert_eq!(summary.metrics.statx_count, 1);
    }

    #[test]
    fn initramfs_protocol_vectors_match_frozen_vfs_codec() {
        let open = openat_inline_message(0, INITRAMFS_BOOT_MARKER_PATH, 0, 0).expect("open");
        assert_eq!(open.opcode, VFS_OP_OPENAT);
        let decoded_open = OpenAtInlinePath::decode(open.as_slice()).expect("decode open");
        assert_eq!(decoded_open.path, INITRAMFS_BOOT_MARKER_PATH);

        let read = read_message(ReadWriteRequest {
            fd: 10,
            buf_ptr: 0,
            len: 32,
        })
        .expect("read");
        assert_eq!(read.opcode, VFS_OP_READ);
        assert_eq!(read.as_slice(), &ReadWriteArgs::new(10, 0, 32).encode());

        let statx = statx_inline_message(0, INITRAMFS_BOOT_MARKER_PATH, 0, 0).expect("statx");
        let decoded_statx = StatxInlinePath::decode(statx.as_slice()).expect("decode statx");
        assert_eq!(decoded_statx.path, INITRAMFS_BOOT_MARKER_PATH);
    }

    #[test]
    fn initramfs_mount_gate_routes_with_policy_denial() {
        let router = MountRouter::new(
            0x4800_0000_0000_0000,
            DevFsBackend::default(),
            InitramfsBackend::new(4096),
        );
        let mut svc = VfsService::with_backend(router);
        svc.mount(DEV_CONSOLE_PATH_PTR, 1).expect("mount devfs");
        svc.mount(INITRAMFS_BOOT_MARKER_PATH_PTR, 2)
            .expect("mount initramfs");
        svc.set_policy(
            MountNamespacePolicy::deny_all()
                .with_prefix(b"/dev")
                .with_prefix(b"/initramfs"),
        );

        let open_init = svc
            .handle_request(
                openat_inline_message(0, INITRAMFS_BOOT_MARKER_PATH, 0, 0).expect("open"),
            )
            .expect("initramfs open");
        assert_eq!(open_init.opcode, VFS_OP_OPENAT);

        let denied = svc.handle_request(openat_inline_message(0, b"denied", 0, 0).expect("open"));
        assert_eq!(denied, Err(VfsError::PermissionDenied));
    }

    #[test]
    fn inline_statx_routes_to_initramfs_by_real_path_bytes() {
        let mut cpio_data = Vec::new();
        push_entry(
            &mut cpio_data,
            "sbin/driver_manager",
            0o100755,
            &[0xAA; 256],
        );
        push_entry(&mut cpio_data, "TRAILER!!!", 0, &[]);
        let leaked: &'static [u8] = Box::leak(cpio_data.into_boxed_slice());
        let router = MountRouter::new(
            0x4800_0000_0000_0000,
            DevFsBackend::default(),
            InitramfsBackend::from_cpio_newc_static(leaked),
        );
        let mut svc = VfsService::with_backend(router);
        svc.set_policy(MountNamespacePolicy::deny_all().with_prefix(b"/initramfs"));

        let reply = svc
            .handle_request(
                statx_inline_message(0, INITRAMFS_DRIVER_MANAGER_PATH, 0, 0).expect("statx inline"),
            )
            .expect("statx reply");

        assert_eq!(reply.opcode, yarm_ipc_abi::vfs_abi::VFS_OP_STATX);
        assert_eq!(decode_reply_u64(reply), 256);
    }

    #[test]
    fn initramfs_lifecycle_gate_covers_mount_failure_recovery_and_close() {
        let mut svc = VfsService::with_backend(InitramfsBackend::new(4096));
        svc.mount(INITRAMFS_BOOT_MARKER_PATH_PTR, 2).expect("mount");

        let open = svc
            .handle_request(
                openat_inline_message(0, INITRAMFS_BOOT_MARKER_PATH, 0, 0).expect("open"),
            )
            .expect("open reply");
        let fd = decode_reply_u64(open);

        svc.mark_mount_failed(INITRAMFS_BOOT_MARKER_PATH_PTR)
            .expect("mark failed");
        svc.recover_mount(INITRAMFS_BOOT_MARKER_PATH_PTR)
            .expect("recover");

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
                .expect("read")
            ),
            Err(VfsError::BadFd)
        );

        svc.unmount(INITRAMFS_BOOT_MARKER_PATH_PTR)
            .expect("unmount");
        assert_eq!(svc.active_mounts(), 0);
    }

    #[test]
    fn initramfs_inflight_fd_survives_mount_failure_until_close() {
        let mut svc = VfsService::with_backend(InitramfsBackend::new(4096));
        svc.mount(INITRAMFS_BOOT_MARKER_PATH_PTR, 2).expect("mount");
        let open = svc
            .handle_request(
                openat_inline_message(0, INITRAMFS_BOOT_MARKER_PATH, 0, 0).expect("open"),
            )
            .expect("open reply");
        let fd = decode_reply_u64(open);

        svc.mark_mount_failed(INITRAMFS_BOOT_MARKER_PATH_PTR)
            .expect("mark failed");
        let read_failed = svc
            .handle_request(
                read_message(ReadWriteRequest {
                    fd,
                    buf_ptr: 0,
                    len: 128,
                })
                .expect("read"),
            )
            .expect("read while failed");
        assert_eq!(decode_reply_u64(read_failed), 128);

        svc.recover_mount(INITRAMFS_BOOT_MARKER_PATH_PTR)
            .expect("recover");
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
                .expect("read")
            ),
            Err(VfsError::BadFd)
        );
    }

    #[test]
    fn initramfs_read_returns_init_bytes_when_cpio_backed() {
        let mut cpio = Vec::new();
        push_entry(&mut cpio, "init", 0o100755, b"\x7fELFinit-binary");
        push_entry(&mut cpio, "TRAILER!!!", 0, &[]);
        let leaked: &'static [u8] = Box::leak(cpio.into_boxed_slice());
        let mut svc =
            InitramfsService::with_backend(InitramfsBackend::from_cpio_newc_static(leaked));
        let fd = decode_reply_u64(
            svc.handle(openat_inline_message(0, b"/initramfs/init", 0, 0).expect("open"))
                .expect("open r"),
        );
        let reply = svc
            .handle(
                read_message(ReadWriteRequest {
                    fd,
                    buf_ptr: 0,
                    len: 64,
                })
                .expect("read"),
            )
            .expect("read r");
        let (status, n, bytes) =
            DecodedReply::decode_read_extended(reply.as_slice()).expect("decode");
        assert_eq!(status, 0);
        assert_eq!(n, 15);
        assert_eq!(&bytes[..n as usize], b"\x7fELFinit-binary");
    }

    #[test]
    fn build_runtime_backend_uses_placeholder_when_boot_initrd_missing() {
        // VFS-RING1 recovery: the startup slots are one process-global fixture; the install / read
        // / restore interval is exclusive, and the guard restores the slots when it drops.
        let _slots = yarm_user_rt::runtime::startup_slots_exclusive();
        yarm_user_rt::runtime::install_startup_arg_slots([0u64; 18]);
        let (_backend, source, _entries) = build_runtime_backend();
        assert_eq!(source, InitramfsBackendSource::Placeholder);
    }

    #[test]
    fn build_runtime_backend_uses_placeholder_when_no_initrd_slots() {
        // VFS-RING1 recovery: the startup slots are one process-global fixture; the install / read
        // / restore interval is exclusive, and the guard restores the slots when it drops.
        let _slots = yarm_user_rt::runtime::startup_slots_exclusive();
        // Reset slots to all zeros (no initrd)
        yarm_user_rt::runtime::install_startup_arg_slots([0u64; 18]);
        let (_backend, source, _entries) = build_runtime_backend();
        assert_eq!(source, InitramfsBackendSource::Placeholder);
    }

    #[test]
    fn build_runtime_backend_uses_cpio_when_startup_slots_set() {
        // VFS-RING1 recovery: the startup slots are one process-global fixture; the install / read
        // / restore interval is exclusive, and the guard restores the slots when it drops.
        let _slots = yarm_user_rt::runtime::startup_slots_exclusive();
        let mut cpio_data = Vec::new();
        push_entry(
            &mut cpio_data,
            "sbin/driver_manager",
            0o100755,
            b"\x7fELFdriver",
        );
        push_entry(&mut cpio_data, "TRAILER!!!", 0, &[]);
        let leaked: &'static [u8] = Box::leak(cpio_data.into_boxed_slice());

        let mut slots = [0u64; 18];
        slots[15] = leaked.as_ptr() as u64; // initrd_ptr
        slots[16] = leaked.len() as u64; // initrd_len
        yarm_user_rt::runtime::install_startup_arg_slots(slots);

        let (_backend, source, entries) = build_runtime_backend();
        assert_eq!(source, InitramfsBackendSource::Cpio);
        assert!(entries >= 1);
    }

    #[test]
    fn build_runtime_backend_keeps_cpio_source_for_present_but_invalid_initrd() {
        // VFS-RING1 recovery: the startup slots are one process-global fixture; the install / read
        // / restore interval is exclusive, and the guard restores the slots when it drops.
        let _slots = yarm_user_rt::runtime::startup_slots_exclusive();
        let invalid: &'static [u8] = Box::leak(vec![1u8, 2, 3, 4, 5, 6].into_boxed_slice());
        let mut slots = [0u64; 18];
        slots[15] = invalid.as_ptr() as u64;
        slots[16] = invalid.len() as u64;
        yarm_user_rt::runtime::install_startup_arg_slots(slots);

        let (mut backend, source, entries) = build_runtime_backend();
        assert_eq!(source, InitramfsBackendSource::Cpio);
        assert_eq!(entries, 0);
        assert_eq!(backend.statx_path(INITRAMFS_DRIVER_MANAGER_PATH), Ok(1536));
    }

    #[test]
    fn initramfs_read_returns_elf_magic_for_cpio_backed_driver_manager() {
        let mut cpio_data = Vec::new();
        push_entry(
            &mut cpio_data,
            "sbin/driver_manager",
            0o100755,
            b"\x7fELFdm-binary",
        );
        push_entry(&mut cpio_data, "TRAILER!!!", 0, &[]);
        let leaked: &'static [u8] = Box::leak(cpio_data.into_boxed_slice());

        let mut svc =
            InitramfsService::with_backend(InitramfsBackend::from_cpio_newc_static(leaked));
        use super::super::archive::INITRAMFS_DRIVER_MANAGER_PATH;
        let fd = decode_reply_u64(
            svc.handle(
                openat_inline_message(0, INITRAMFS_DRIVER_MANAGER_PATH, 0, 0).expect("open"),
            )
            .expect("open r"),
        );
        let reply = svc
            .handle(
                read_message(ReadWriteRequest {
                    fd,
                    buf_ptr: 0,
                    len: 64,
                })
                .expect("read"),
            )
            .expect("read r");
        let (status, n, bytes) =
            DecodedReply::decode_read_extended(reply.as_slice()).expect("decode");
        assert_eq!(status, 0);
        assert!(n >= 4);
        assert_eq!(&bytes[..4], b"\x7fELF");
    }

    // ── VFS-CORRECT1A: the production client against the resident handler ─────────

    use yarm_ipc_abi::vfs_abi::{
        VFS_INLINE_READ_MAX, VFS_STATUS_ERR_BAD_FD, VFS_STATUS_ERR_INVALID_PATH,
        VFS_STATUS_ERR_UNSUPPORTED,
    };
    use yarm_user_rt::syscall::{ReceivedMessage, SyscallError};
    use yarm_user_rt::vfs_client::{
        VfsClientError, VfsTransport, vfs_close_with, vfs_openat_with, vfs_read_with,
        vfs_statx_with,
    };

    const SENTINEL: u8 = 0xA5;

    fn fixture_byte(i: usize) -> u8 {
        ((i * 131 + 43) & 0xFF) as u8
    }

    fn fixture() -> Vec<u8> {
        (0..300).map(fixture_byte).collect()
    }

    /// The bytes staged into every initramfs are the formula's bytes.
    #[test]
    fn vc1a_committed_fixture_matches_its_formula() {
        let committed = include_bytes!("../../../../../scripts/fixtures/vfs-fixture.bin");
        assert_eq!(committed.len(), 300);
        assert_eq!(&committed[..], &fixture()[..]);
    }

    /// Requests go to `handle_completion`; the reply comes back the way NR 7 delivers it: the
    /// payload only (opcode 0), no capability.
    struct Loopback {
        svc: InitramfsService,
        reply: Option<Message>,
        calls: usize,
        recvs: usize,
    }

    impl VfsTransport for Loopback {
        fn call(&mut self, msg: &Message) -> Result<(), SyscallError> {
            self.calls += 1;
            let reply = self.svc.handle_completion(*msg);
            self.reply =
                Some(Message::with_header(10000, 0, 0, None, reply.as_slice()).expect("nr7"));
            Ok(())
        }
        fn recv(&mut self) -> Result<Option<ReceivedMessage>, SyscallError> {
            self.recvs += 1;
            Ok(self.reply.take().map(|message| ReceivedMessage {
                message,
                reply_cap: None,
                transferred_cap: None,
                sender_tid: 10000,
            }))
        }
    }

    fn loopback_with_fixture() -> Loopback {
        let mut cpio = Vec::new();
        push_entry(&mut cpio, "init", 0o100755, b"\x7fELFinit-binary");
        push_entry(&mut cpio, "etc/vfs-fixture", 0o100644, &fixture());
        push_entry(&mut cpio, "TRAILER!!!", 0, &[]);
        let leaked: &'static [u8] = Box::leak(cpio.into_boxed_slice());
        Loopback {
            svc: InitramfsService::with_backend(InitramfsBackend::from_cpio_newc_static(leaked)),
            reply: None,
            calls: 0,
            recvs: 0,
        }
    }

    #[test]
    fn vc1a_fixture_reads_exactly_across_inline_boundaries() {
        let mut t = loopback_with_fixture();
        let fd = vfs_openat_with(&mut t, b"/initramfs/etc/vfs-fixture", 0).expect("open");
        assert_eq!(
            vfs_statx_with(&mut t, b"/initramfs/etc/vfs-fixture"),
            Ok(300)
        );
        // Successive destinations of different sizes; 200 and 512 exceed one completion.
        let sizes = [13usize, 200, 1, 104, 64, 512];
        let expected = [13usize, 104, 1, 104, 64, 14];
        let mut offset = 0usize;
        for (size, want) in sizes.iter().zip(expected.iter()) {
            let mut region = [SENTINEL; 600];
            let n = vfs_read_with(&mut t, fd, &mut region[..*size]).expect("read");
            assert_eq!(n, *want, "read of {} at {}", size, offset);
            for (k, b) in region[..n].iter().enumerate() {
                assert_eq!(*b, fixture_byte(offset + k), "byte {}", offset + k);
            }
            assert!(
                region[n..].iter().all(|&b| b == SENTINEL),
                "tail of read {}",
                size
            );
            offset += n;
        }
        assert_eq!(offset, 300);
        // End of file, repeatedly; a zero-length request; end of file again.
        let mut region = [SENTINEL; 64];
        assert_eq!(vfs_read_with(&mut t, fd, &mut region[..50]), Ok(0));
        assert_eq!(vfs_read_with(&mut t, fd, &mut region[..0]), Ok(0));
        assert_eq!(vfs_read_with(&mut t, fd, &mut region[..32]), Ok(0));
        assert!(region.iter().all(|&b| b == SENTINEL));
        assert_eq!(vfs_close_with(&mut t, fd), Ok(0));
        // After close the fd is gone.
        assert_eq!(
            vfs_read_with(&mut t, fd, &mut region[..8]),
            Err(VfsClientError::Status(VFS_STATUS_ERR_BAD_FD))
        );
        assert_eq!(t.calls, t.recvs);
    }

    #[test]
    fn vc1a_backend_cursor_advances_only_by_the_delivered_bytes() {
        let mut t = loopback_with_fixture();
        let fd = vfs_openat_with(&mut t, b"/initramfs/etc/vfs-fixture", 0).expect("open");
        // A request far beyond one completion: the backend is asked for at most 104 bytes.
        let mut big = [SENTINEL; 4096];
        assert_eq!(vfs_read_with(&mut t, fd, &mut big), Ok(VFS_INLINE_READ_MAX));
        let mut next = [SENTINEL; 1];
        assert_eq!(vfs_read_with(&mut t, fd, &mut next), Ok(1));
        assert_eq!(next[0], fixture_byte(VFS_INLINE_READ_MAX));
    }

    /// The resident handler's own cap, without the client in front of it: the client never asks
    /// for more than 104 bytes, so only a raw request reaches the server's limit. A READ asking
    /// for 4096 bytes is answered with exactly 104 bytes, and the backend's cursor advanced by
    /// exactly those 104 (the next READ starts at byte 104).
    #[test]
    fn vc1a_resident_handler_caps_an_oversized_read_before_the_backend() {
        use yarm_ipc_abi::vfs_abi::{
            VFS_OP_READ, VfsCompletionExpect, VfsCompletionOutcome, validate_vfs_completion,
        };
        let mut t = loopback_with_fixture();
        let fd = vfs_openat_with(&mut t, b"/initramfs/etc/vfs-fixture", 0).expect("open");
        let raw_read = |svc: &mut InitramfsService, len: u64| {
            svc.handle_completion(
                read_message(ReadWriteRequest {
                    fd,
                    buf_ptr: 0,
                    len,
                })
                .expect("read"),
            )
        };
        let first = raw_read(&mut t.svc, 4096);
        let expect = VfsCompletionExpect {
            op: VFS_OP_READ,
            fd,
            requested: VFS_INLINE_READ_MAX as u64,
        };
        match validate_vfs_completion(expect, first.as_slice(), false) {
            Ok(VfsCompletionOutcome::Ok { value, data }) => {
                assert_eq!(value, VFS_INLINE_READ_MAX as u64);
                assert_eq!(data, &fixture()[..VFS_INLINE_READ_MAX]);
            }
            other => panic!("oversized READ: {:?}", other),
        }
        let second = raw_read(&mut t.svc, 1);
        match validate_vfs_completion(
            VfsCompletionExpect {
                requested: 1,
                ..expect
            },
            second.as_slice(),
            false,
        ) {
            Ok(VfsCompletionOutcome::Ok { value: 1, data }) => {
                assert_eq!(data, &[fixture_byte(VFS_INLINE_READ_MAX)]);
            }
            other => panic!("READ after the capped one: {:?}", other),
        }
    }

    #[test]
    fn vc1a_errors_travel_in_the_payload_and_a_valid_request_still_works() {
        let mut t = loopback_with_fixture();
        assert_eq!(
            vfs_openat_with(&mut t, b"/initramfs/etc/vfs-missing", 0),
            Err(VfsClientError::Status(VFS_STATUS_ERR_INVALID_PATH))
        );
        let mut buf = [SENTINEL; 16];
        assert_eq!(
            vfs_read_with(&mut t, 9999, &mut buf),
            Err(VfsClientError::Status(VFS_STATUS_ERR_BAD_FD))
        );
        assert!(buf.iter().all(|&b| b == SENTINEL));
        let fd = vfs_openat_with(&mut t, b"/initramfs/etc/vfs-fixture", 0).expect("open");
        assert_eq!(vfs_read_with(&mut t, fd, &mut buf[..4]), Ok(4));
        assert_eq!(&buf[..4], &fixture()[..4]);
    }

    #[test]
    fn vc1a_a_backend_without_bytes_never_reports_a_count() {
        // The placeholder backend (no CPIO mapped) knows file lengths but holds no bytes: the
        // baseline reported `ReadLen(64)` for it. The completion is UNSUPPORTED instead.
        let mut t = Loopback {
            svc: InitramfsService::with_backend(InitramfsBackend::new(8192)),
            reply: None,
            calls: 0,
            recvs: 0,
        };
        let fd = vfs_openat_with(&mut t, b"/initramfs/boot-marker", 0).expect("open");
        let mut buf = [SENTINEL; 64];
        assert_eq!(
            vfs_read_with(&mut t, fd, &mut buf),
            Err(VfsClientError::Status(VFS_STATUS_ERR_UNSUPPORTED))
        );
        assert!(buf.iter().all(|&b| b == SENTINEL));
    }
}
