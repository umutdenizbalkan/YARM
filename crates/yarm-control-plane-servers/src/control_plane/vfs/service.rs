// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

#[cfg(all(test, feature = "legacy-tests"))]
use yarm::kernel::boot::KernelState;
use yarm_fs_servers::common::service::FsService;
#[cfg(all(test, feature = "legacy-tests"))]
use yarm_fs_servers::common::vfs_ipc::VfsBackend;
use yarm_fs_servers::common::vfs_ipc::VfsError;
use yarm_fs_servers::common::vfs_ipc::{
    InMemoryBackend, ReadWriteRequest, close_message, dup_message, epoll_create1_message,
    epoll_ctl_message, epoll_pwait_message, fcntl_message, ioctl_message, openat_inline_message,
    poll_message, read_message, sendfile_message, statx_inline_message, write_message,
};
use yarm_srv_common::service_loop::run_typed_request_loop;
use yarm_srv_common::vfs_reply::VfsReply;
#[cfg(all(test, feature = "legacy-tests"))]
use yarm_user_rt::capability::CapId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VfsLoopSummary {
    pub fd: u64,
    pub dup_fd: u64,
    pub epoll_fd: u64,
    pub handled: usize,
}

#[cfg(all(test, feature = "legacy-tests"))]
const VFS_ROUNDTRIP_RECV_TIMEOUT_TICKS: u64 = 1;

#[cfg(all(test, feature = "legacy-tests"))]
fn path_bytes_from_id(path_id: u64) -> Option<&'static [u8]> {
    use yarm_fs_servers::devfs::{
        DEV_CONSOLE_PATH, DEV_CONSOLE_PATH_PTR, DEV_NULL_PATH, DEV_NULL_PATH_PTR,
    };
    use yarm_fs_servers::initramfs::{INITRAMFS_BOOT_MARKER_PATH, INITRAMFS_BOOT_MARKER_PATH_PTR};
    match path_id {
        DEV_NULL_PATH_PTR => Some(DEV_NULL_PATH),
        DEV_CONSOLE_PATH_PTR => Some(DEV_CONSOLE_PATH),
        INITRAMFS_BOOT_MARKER_PATH_PTR => Some(INITRAMFS_BOOT_MARKER_PATH),
        _ => None,
    }
}

fn decode_fd_reply(reply: yarm_user_rt::ipc::Message) -> Result<u64, VfsError> {
    VfsReply::from_opcode_payload_checked(reply.opcode, reply.as_slice())
        .map_err(|_| VfsError::Malformed)?
        .expect_fd(reply.opcode)
        .map_err(|_| VfsError::Malformed)
}

pub fn run_request_loop(
    vfs: &mut FsService<InMemoryBackend>,
    path: &[u8],
) -> Result<VfsLoopSummary, VfsError> {
    let reply = run_typed_request_loop(
        vfs,
        [openat_inline_message(0, path, 0, 0).map_err(|_| VfsError::Malformed)?],
    )?[0];
    let fd = decode_fd_reply(reply)?;
    let dup_fd = decode_fd_reply(
        run_typed_request_loop(vfs, [dup_message(fd).map_err(|_| VfsError::Malformed)?])?[0],
    )?;
    let epoll_fd = decode_fd_reply(
        run_typed_request_loop(
            vfs,
            [epoll_create1_message(0).map_err(|_| VfsError::Malformed)?],
        )?[0],
    )?;
    let _ = run_typed_request_loop(
        vfs,
        [
            read_message(ReadWriteRequest {
                fd,
                buf_ptr: 0x2000,
                len: 64,
            })
            .map_err(|_| VfsError::Malformed)?,
            write_message(ReadWriteRequest {
                fd,
                buf_ptr: 0x3000,
                len: 32,
            })
            .map_err(|_| VfsError::Malformed)?,
            statx_inline_message(0, path, 0, 0).map_err(|_| VfsError::Malformed)?,
            ioctl_message(fd, 0x1234, 0x55).map_err(|_| VfsError::Malformed)?,
            fcntl_message(fd, 3, 9).map_err(|_| VfsError::Malformed)?,
            poll_message(0x9000, 2, 10).map_err(|_| VfsError::Malformed)?,
            epoll_ctl_message(epoll_fd, 1, fd, 0xA000).map_err(|_| VfsError::Malformed)?,
            epoll_pwait_message(epoll_fd, 0xB000, 4, 10).map_err(|_| VfsError::Malformed)?,
            sendfile_message(fd, dup_fd, 0xC000, 99).map_err(|_| VfsError::Malformed)?,
            close_message(yarm_fs_servers::common::vfs_ipc::CloseRequest { fd: dup_fd })
                .map_err(|_| VfsError::Malformed)?,
            close_message(yarm_fs_servers::common::vfs_ipc::CloseRequest { fd })
                .map_err(|_| VfsError::Malformed)?,
            close_message(yarm_fs_servers::common::vfs_ipc::CloseRequest { fd: epoll_fd })
                .map_err(|_| VfsError::Malformed)?,
        ],
    )?;
    Ok(VfsLoopSummary {
        fd,
        dup_fd,
        epoll_fd,
        handled: vfs.handled_count(),
    })
}

#[cfg(all(test, feature = "legacy-tests"))]
fn map_kernel_ipc_err<T>(
    result: Result<T, yarm::kernel::boot::KernelError>,
) -> Result<T, VfsError> {
    result.map_err(|_| VfsError::Unsupported)
}

#[cfg(all(test, feature = "legacy-tests"))]
fn map_kernel_ipc_error(_: yarm::kernel::boot::KernelError) -> VfsError {
    VfsError::Unsupported
}

#[cfg(all(test, feature = "legacy-tests"))]
fn roundtrip_ipc<B: VfsBackend>(
    runtime: &mut impl VfsKernelIpcRuntime,
    vfs: &mut FsService<B>,
    client_send_cap: CapId,
    server_recv_cap: CapId,
    server_send_cap: CapId,
    client_recv_cap: CapId,
    request: yarm_user_rt::ipc::Message,
) -> Result<yarm_user_rt::ipc::Message, VfsError> {
    runtime.synthetic_roundtrip_call_reply_with_budget(
        vfs,
        client_send_cap,
        server_recv_cap,
        server_send_cap,
        client_recv_cap,
        request,
        VFS_ROUNDTRIP_RECV_TIMEOUT_TICKS,
    )
}

#[cfg(all(test, feature = "legacy-tests"))]
pub trait VfsKernelIpcRuntime {
    fn create_endpoint(&mut self, depth: usize) -> Result<(usize, CapId, CapId), VfsError>;

    fn synthetic_roundtrip_call_reply_with_budget<B: VfsBackend>(
        &mut self,
        vfs: &mut FsService<B>,
        client_send_cap: CapId,
        server_recv_cap: CapId,
        _server_send_cap: CapId,
        client_recv_cap: CapId,
        request: yarm_user_rt::ipc::Message,
        recv_timeout_ticks: u64,
    ) -> Result<yarm_user_rt::ipc::Message, VfsError>;
}

#[cfg(all(test, feature = "legacy-tests"))]
impl VfsKernelIpcRuntime for KernelState {
    fn create_endpoint(&mut self, depth: usize) -> Result<(usize, CapId, CapId), VfsError> {
        map_kernel_ipc_err(self.create_endpoint(depth))
    }

    fn synthetic_roundtrip_call_reply_with_budget<B: VfsBackend>(
        &mut self,
        vfs: &mut FsService<B>,
        client_send_cap: CapId,
        server_recv_cap: CapId,
        _server_send_cap: CapId,
        client_recv_cap: CapId,
        request: yarm_user_rt::ipc::Message,
        recv_timeout_ticks: u64,
    ) -> Result<yarm_user_rt::ipc::Message, VfsError> {
        super::super::ipc_roundtrip::synthetic_roundtrip_call_reply_with_budget(
            self,
            vfs,
            client_send_cap,
            server_recv_cap,
            client_recv_cap,
            request,
            recv_timeout_ticks,
            map_kernel_ipc_error,
            || VfsError::Malformed,
            || VfsError::Unsupported,
        )
    }
}

#[allow(dead_code)]
#[cfg(all(test, feature = "legacy-tests"))]
fn roundtrip_ipc_with_budget<B: VfsBackend>(
    runtime: &mut impl VfsKernelIpcRuntime,
    vfs: &mut FsService<B>,
    client_send_cap: CapId,
    server_recv_cap: CapId,
    server_send_cap: CapId,
    client_recv_cap: CapId,
    request: yarm_user_rt::ipc::Message,
    recv_timeout_ticks: u64,
) -> Result<yarm_user_rt::ipc::Message, VfsError> {
    runtime.synthetic_roundtrip_call_reply_with_budget(
        vfs,
        client_send_cap,
        server_recv_cap,
        server_send_cap,
        client_recv_cap,
        request,
        recv_timeout_ticks,
    )
}

#[cfg(all(test, feature = "legacy-tests"))]
pub fn run_request_loop_over_kernel_ipc(
    runtime: &mut impl VfsKernelIpcRuntime,
    vfs: &mut FsService<impl VfsBackend>,
    path_id: u64,
) -> Result<VfsLoopSummary, VfsError> {
    let path = path_bytes_from_id(path_id).ok_or(VfsError::InvalidPath)?;
    let (_, client_send_cap, server_recv_cap) = runtime.create_endpoint(16)?;
    let (_, server_send_cap, client_recv_cap) = runtime.create_endpoint(16)?;

    let open_reply = roundtrip_ipc(
        runtime,
        vfs,
        client_send_cap,
        server_recv_cap,
        server_send_cap,
        client_recv_cap,
        openat_inline_message(0, path, 0, 0).map_err(|_| VfsError::Malformed)?,
    )?;
    let fd = decode_fd_reply(open_reply)?;

    let dup_fd = decode_fd_reply(roundtrip_ipc(
        runtime,
        vfs,
        client_send_cap,
        server_recv_cap,
        server_send_cap,
        client_recv_cap,
        dup_message(fd).map_err(|_| VfsError::Malformed)?,
    )?)?;

    let epoll_fd = decode_fd_reply(roundtrip_ipc(
        runtime,
        vfs,
        client_send_cap,
        server_recv_cap,
        server_send_cap,
        client_recv_cap,
        epoll_create1_message(0).map_err(|_| VfsError::Malformed)?,
    )?)?;

    let requests = [
        read_message(ReadWriteRequest {
            fd,
            buf_ptr: 0x2000,
            len: 64,
        })
        .map_err(|_| VfsError::Malformed)?,
        write_message(ReadWriteRequest {
            fd,
            buf_ptr: 0x3000,
            len: 32,
        })
        .map_err(|_| VfsError::Malformed)?,
        statx_inline_message(0, path, 0, 0).map_err(|_| VfsError::Malformed)?,
        ioctl_message(fd, 0x1234, 0x55).map_err(|_| VfsError::Malformed)?,
        fcntl_message(fd, 3, 9).map_err(|_| VfsError::Malformed)?,
        poll_message(0x9000, 2, 10).map_err(|_| VfsError::Malformed)?,
        epoll_ctl_message(epoll_fd, 1, fd, 0xA000).map_err(|_| VfsError::Malformed)?,
        epoll_pwait_message(epoll_fd, 0xB000, 4, 10).map_err(|_| VfsError::Malformed)?,
        sendfile_message(fd, dup_fd, 0xC000, 99).map_err(|_| VfsError::Malformed)?,
        close_message(yarm_fs_servers::common::vfs_ipc::CloseRequest { fd: dup_fd })
            .map_err(|_| VfsError::Malformed)?,
        close_message(yarm_fs_servers::common::vfs_ipc::CloseRequest { fd })
            .map_err(|_| VfsError::Malformed)?,
        close_message(yarm_fs_servers::common::vfs_ipc::CloseRequest { fd: epoll_fd })
            .map_err(|_| VfsError::Malformed)?,
    ];
    for request in requests {
        let _ = roundtrip_ipc(
            runtime,
            vfs,
            client_send_cap,
            server_recv_cap,
            server_send_cap,
            client_recv_cap,
            request,
        )?;
    }

    Ok(VfsLoopSummary {
        fd,
        dup_fd,
        epoll_fd,
        handled: vfs.handled_count(),
    })
}

#[cfg(all(test, feature = "legacy-tests"))]
pub fn run_with_kernel_ipc(
    runtime: &mut impl VfsKernelIpcRuntime,
    path_id: u64,
) -> Result<VfsLoopSummary, VfsError> {
    let mut vfs = FsService::with_backend(InMemoryBackend::new());
    run_request_loop_over_kernel_ipc(runtime, &mut vfs, path_id)
}

/// VFS-PERF1 (`vfs-perf-witness`, default off) — what VFS did, counted where it does it, so the
/// benchmark reads measured numbers instead of counting log lines: client requests received (the
/// counter query itself excluded), NR 6 backend calls, backend reply receives, NR 7 client
/// replies, NR 21 caller-session and liveness queries, and this process's NR 15 calls
/// (`yarm_user_rt::syscall::debug_log_calls`). Init reads them with
/// `VP1_OP_VFS_COUNTERS`, answered before anything is logged or counted for that query.
#[cfg(feature = "vfs-perf-witness")]
mod vp1 {
    use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
    pub static REQUESTS: AtomicU64 = AtomicU64::new(0);
    pub static BACKEND_CALLS: AtomicU64 = AtomicU64::new(0);
    pub static BACKEND_RECVS: AtomicU64 = AtomicU64::new(0);
    pub static CLIENT_REPLIES: AtomicU64 = AtomicU64::new(0);
    pub static SESSION_QUERIES: AtomicU64 = AtomicU64::new(0);
    pub static LIVENESS_QUERIES: AtomicU64 = AtomicU64::new(0);
    pub fn bump(c: &AtomicU64) {
        c.fetch_add(1, Relaxed);
    }
    pub fn snapshot() -> [u64; 7] {
        [
            REQUESTS.load(Relaxed),
            yarm_user_rt::syscall::debug_log_calls(),
            BACKEND_CALLS.load(Relaxed),
            BACKEND_RECVS.load(Relaxed),
            CLIENT_REPLIES.load(Relaxed),
            SESSION_QUERIES.load(Relaxed),
            LIVENESS_QUERIES.load(Relaxed),
        ]
    }
    /// Answer init's counter query on its reply capability; `true` if it was one. The eighth
    /// word is the number of grant copies whose release is parked (VFS-LIFETIME1): slots VFS
    /// still occupies until its next request retries them, which VS1's F16 ledger accounts.
    pub fn answer(msg: &yarm_user_rt::ipc::Message, reply_cap: u64, parked: usize) -> bool {
        if msg.opcode != yarm_fs_servers::ramfs::perf_witness::VP1_OP_VFS_COUNTERS
            || msg.sender_tid.0 != 1
        {
            return false;
        }
        let s = snapshot();
        let mut buf = [0u8; 64];
        for (i, v) in s
            .iter()
            .chain(core::iter::once(&(parked as u64)))
            .enumerate()
        {
            buf[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
        }
        if let Ok(m) = yarm_user_rt::ipc::Message::with_header(0, 0, 0, None, &buf) {
            // SAFETY: the one-shot reply capability of init's query.
            if let Err(err) = unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &m) } {
                yarm_user_rt::user_log!("VFS_QUERY_REPLY_REFUSED err={:?}", err);
            }
        }
        true
    }
}

/// VFS-SESSION1 — the same counters, bumped by a lane or by the dispatcher's outbox drain.
pub(crate) fn vp1_note(_event: Vp1Event) {
    #[cfg(feature = "vfs-perf-witness")]
    vp1::bump(match _event {
        Vp1Event::BackendCall => &vp1::BACKEND_CALLS,
        Vp1Event::BackendRecv => &vp1::BACKEND_RECVS,
        Vp1Event::ClientReply => &vp1::CLIENT_REPLIES,
        Vp1Event::Liveness => &vp1::LIVENESS_QUERIES,
    });
}

#[derive(Clone, Copy)]
pub(crate) enum Vp1Event {
    BackendCall,
    BackendRecv,
    ClientReply,
    Liveness,
}

/// Count one VFS-PERF1 event (nothing without `vfs-perf-witness`).
macro_rules! vp1_count {
    ($c:ident) => {
        #[cfg(feature = "vfs-perf-witness")]
        vp1::bump(&vp1::$c);
    };
}

/// VFS-CORRECT1B — the 4-byte mount-administration status reply. It carries no capability: a
/// refused commit's capability stays in VFS's retained record (a transfer would only add a copy at
/// the caller; VFS's own would remain).
pub(crate) fn mount_status_message(status: u32) -> yarm_user_rt::ipc::Message {
    yarm_user_rt::ipc::Message::with_header(0, 0, 0, None, &status.to_le_bytes())
        .expect("a 4-byte status fits a reply")
}

fn mount_admin_reply(reply_cap: u64, status: u32) {
    let reply = mount_status_message(status);
    // SAFETY: the one-shot reply capability of the request being answered.
    if let Err(err) = unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &reply) } {
        yarm_user_rt::user_log!("VFS_MOUNT_ADMIN_REPLY_FAIL status={} err={:?}", status, err);
    }
}

/// VFS-CORRECT1B — move every message waiting on the admin endpoint into the staged table while
/// it has room (deadline-0 receives, so this never blocks). A message that reached this endpoint
/// was sent by a holder of its SEND capability: that is the administrator's authority.
///
/// VFS-SESSION1: the administrator also hands VFS, here, the SEND capability for VFS's own
/// endpoint (`VFS_OP_ADMIN_SELF_SEND`) and a lane reply endpoint per mount
/// (`VFS_OP_MOUNT_STAGE_LANE`), recorded in `world`.
fn drain_mount_admin_endpoint(
    admin_recv: u64,
    admin: &mut yarm_fs_servers::common::mount_admin::MountAdmin,
    world: &super::lanes::World,
) {
    use yarm_fs_servers::common::mount_admin::StageOutcome;
    while admin.has_room() {
        // SAFETY: VFS's own admin RECEIVE capability.
        let Ok(Some(m)) = (unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(admin_recv, 0) })
        else {
            break;
        };
        let cap = m.transferred_cap().map(|c| c.0);
        if m.opcode == yarm_ipc_abi::vfs_abi::VFS_OP_ADMIN_SELF_SEND {
            let first = cap.is_some()
                && world
                    .self_send
                    .compare_exchange(
                        0,
                        cap.unwrap_or(0),
                        core::sync::atomic::Ordering::SeqCst,
                        core::sync::atomic::Ordering::SeqCst,
                    )
                    .is_ok();
            yarm_user_rt::user_log!(
                "VFS_ADMIN_SELF_SEND sender_tid={} cap={} accepted={}",
                m.sender_tid.0,
                cap.unwrap_or(0),
                first as u8
            );
            continue;
        }
        if m.opcode == yarm_ipc_abi::vfs_abi::VFS_OP_MOUNT_STAGE_ADMIN {
            let staged = cap.is_some_and(|c| world.stage_admin(m.as_slice(), c));
            yarm_user_rt::user_log!(
                "VFS_MOUNT_STAGE_ADMIN sender_tid={} prefix={} admin_send={} staged={}",
                m.sender_tid.0,
                alloc::string::String::from_utf8_lossy(m.as_slice()),
                cap.unwrap_or(0),
                staged as u8
            );
            continue;
        }
        if m.opcode == yarm_ipc_abi::vfs_abi::VFS_OP_MOUNT_STAGE_LANE {
            let staged = cap.is_some_and(|c| world.stage_lane(m.as_slice(), c));
            yarm_user_rt::user_log!(
                "VFS_MOUNT_STAGE_LANE sender_tid={} prefix={} reply_ep={} staged={}",
                m.sender_tid.0,
                alloc::string::String::from_utf8_lossy(m.as_slice()),
                cap.unwrap_or(0),
                staged as u8
            );
            continue;
        }
        match admin.stage(m.sender_tid.0, m.opcode, cap, m.as_slice()) {
            StageOutcome::Staged(s) => yarm_user_rt::user_log!(
                "VFS_MOUNT_STAGE_RECEIVED sender_tid={} prefix={} flags={} vfs_local_cap={} sender_local_cap={}",
                s.sender_tid,
                alloc::string::String::from_utf8_lossy(s.prefix()),
                s.flags,
                s.backend_cap,
                s.sender_local_cap
            ),
            StageOutcome::Retained {
                backend_cap,
                reason,
            } => yarm_user_rt::user_log!(
                "VFS_MOUNT_STAGE_RETAINED sender_tid={} vfs_local_cap={} reason={}",
                m.sender_tid.0,
                backend_cap,
                reason
            ),
            StageOutcome::Ignored { reason } => yarm_user_rt::user_log!(
                "VFS_MOUNT_STAGE_IGNORED sender_tid={} reason={}",
                m.sender_tid.0,
                reason
            ),
        }
    }
}

/// VFS-CORRECT1B — the registration handshake: one `VFS_OP_STATX` of the prefix through the
/// staged capability, over the production client wrapper and the reply endpoint of the thread
/// committing (the dispatcher before lanes, lane 0 after).
pub(crate) struct MountHandshakeIo {
    pub(crate) reply_recv_cap: u64,
}

impl yarm_fs_servers::common::mount_admin::BackendHandshake for MountHandshakeIo {
    fn handshake(
        &mut self,
        backend_cap: u64,
        prefix: &[u8],
    ) -> Result<(), yarm_fs_servers::common::mount_admin::HandshakeFault> {
        use yarm_fs_servers::common::mount_admin::HandshakeFault;
        use yarm_user_rt::vfs_client::VfsClientError;
        // SAFETY: `backend_cap` is the received capability in VFS's CNode; the reply endpoint is
        // VFS's own. The kernel refuses the call before delivering anything if the capability is
        // stale, not an endpoint, or lacks SEND.
        match unsafe {
            yarm_user_rt::vfs_client::vfs_statx(backend_cap, self.reply_recv_cap, prefix)
        } {
            Ok(_) | Err(VfsClientError::Status(_)) => Ok(()),
            Err(VfsClientError::Send(e)) => Err(HandshakeFault::Refused(e as usize)),
            Err(_) => Err(HandshakeFault::NoValidCompletion),
        }
    }
}

/// VFS-CORRECT1C — the router's kernel: NR 6 + NR 4 to a backend on VFS's backend reply
/// endpoint, NR 7 to the client, NR 21 for the caller's session and a session's liveness.
struct KernelRouterIo {
    backend_reply_recv_cap: u64,
}

impl super::router::RouterIo for KernelRouterIo {
    fn relinquish(
        &mut self,
        cap: u64,
    ) -> Result<yarm_user_rt::syscall::CapRelinquishOutcome, yarm_user_rt::syscall::SyscallError>
    {
        yarm_user_rt::grant_release::relinquish_now(cap)
    }

    fn call_backend(
        &mut self,
        backend: yarm_fs_servers::common::fd_space::BackendRef,
        label: &str,
        request: &yarm_user_rt::ipc::Message,
    ) -> super::router::CallResult {
        use super::router::CallResult;
        vp1_count!(BACKEND_CALLS);
        vfs_trace!(
            "VFS_FORWARD_CALL op={} target={} send_cap={} reply_cap={} instance={}",
            request.opcode,
            label,
            backend.cap,
            self.backend_reply_recv_cap,
            backend.instance
        );
        // SAFETY: VFS's own capabilities: the backend endpoint it routes to, its reply endpoint.
        if let Err(err) = unsafe {
            yarm_user_rt::syscall::ipc_call(backend.cap, self.backend_reply_recv_cap, request)
        } {
            // VFS-CORRECT1A: any NR 6 failure — `WouldBlock` included — delivered nothing.
            yarm_user_rt::user_log!("VFS_FORWARD_CALL_FAIL op={} err={:?}", request.opcode, err);
            return CallResult::NotDelivered;
        }
        vp1_count!(BACKEND_RECVS);
        // SAFETY: VFS's own backend reply endpoint.
        match unsafe { yarm_user_rt::syscall::ipc_recv_v2(self.backend_reply_recv_cap) } {
            Ok(Some(received)) => {
                vfs_trace!(
                    "VFS_BACKEND_REPLY op={} len={} sender_tid={} transferred_cap={}",
                    request.opcode,
                    received.message.len,
                    received.sender_tid,
                    received.transferred_cap.unwrap_or(0)
                );
                CallResult::Reply {
                    message: received.message,
                    has_cap: received.transferred_cap.is_some() || received.reply_cap.is_some(),
                    transferred_cap: received.transferred_cap,
                }
            }
            Ok(None) => {
                yarm_user_rt::user_log!(
                    "VFS_BACKEND_REPLY_RECV_FAIL op={} err=would_block_or_timeout",
                    request.opcode
                );
                CallResult::NoReply
            }
            Err(err) => {
                yarm_user_rt::user_log!(
                    "VFS_BACKEND_REPLY_RECV_FAIL op={} err={:?} reply_cap={}",
                    request.opcode,
                    err,
                    self.backend_reply_recv_cap
                );
                CallResult::NoReply
            }
        }
    }

    fn reply_client(&mut self, reply_cap: u64, reply: &yarm_user_rt::ipc::Message) -> bool {
        vp1_count!(CLIENT_REPLIES);
        // SAFETY: the one-shot reply capability of the request being answered.
        match unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, reply) } {
            Ok(()) => true,
            Err(err) => {
                yarm_user_rt::user_log!(
                    "VFS_CLIENT_REPLY_REFUSED reply_cap={} err={:?}",
                    reply_cap,
                    err
                );
                false
            }
        }
    }

    fn caller_session(
        &mut self,
        reply_cap: u64,
    ) -> Option<(yarm_fs_servers::common::fd_space::SessionId, u64)> {
        vp1_count!(SESSION_QUERIES);
        match yarm_user_rt::syscall::ipc_caller_session(reply_cap) {
            Ok((thread_group_id, incarnation, tid)) => Some((
                yarm_fs_servers::common::fd_space::SessionId {
                    thread_group_id,
                    incarnation,
                },
                tid,
            )),
            Err(err) => {
                yarm_user_rt::user_log!(
                    "VFS_CALLER_SESSION_FAIL reply_cap={} err={:?}",
                    reply_cap,
                    err
                );
                None
            }
        }
    }

    fn session_alive(&mut self, s: yarm_fs_servers::common::fd_space::SessionId) -> Option<bool> {
        vp1_count!(LIVENESS_QUERIES);
        match yarm_user_rt::syscall::ipc_session_live_threads(s.thread_group_id, s.incarnation) {
            Ok(n) => Some(n > 0),
            Err(err) => {
                yarm_user_rt::user_log!(
                    "VFS_SESSION_ALIVE_FAIL tgid={} incarnation={} err={:?}",
                    s.thread_group_id,
                    s.incarnation,
                    err
                );
                None
            }
        }
    }
}

/// One mount commit (VFS-CORRECT1B), shared by the synchronous dispatcher and lane 0: drain the
/// admin endpoint, commit against a copy of the routing table (the handshake is a backend call, so
/// no lock is held across it; only commits change the table, and they run one at a time), publish
/// the copy, and start the lane staged for the prefix. Returns the status for the reply.
pub(crate) fn commit_mount(
    world: &'static super::lanes::World,
    handshake: &mut MountHandshakeIo,
    job: &super::lanes::Job,
) -> u32 {
    let client_id = job.msg.sender_tid.0;
    let prefix = job.msg.as_slice();
    let Some(admin_recv) = world.admin_recv else {
        yarm_user_rt::user_log!(
            "VFS_MOUNT_ADMIN_REFUSED op=commit sender_tid={} status={} reason=no_admin_endpoint",
            client_id,
            yarm_ipc_abi::vfs_abi::VFS_MOUNT_STATUS_ERR_PERMISSION
        );
        return yarm_ipc_abi::vfs_abi::VFS_MOUNT_STATUS_ERR_PERMISSION;
    };
    let mut table = world.mounts.with_lock(|m| *m);
    let (out, retained_len, overflow) = world.admin.with_lock(|admin| {
        drain_mount_admin_endpoint(admin_recv, admin, world);
        let out = admin.commit(client_id, prefix, &mut table, handshake);
        let (retained, overflow) = admin.retained();
        (out, retained.len(), overflow)
    });
    let prefix_str = alloc::string::String::from_utf8_lossy(prefix);
    match out.published_cap {
        Some(cap) => {
            world.mounts.with_lock(|m| *m = table);
            let instance = table.route_instance(prefix).map(|(_, i, _)| i).unwrap_or(0);
            yarm_user_rt::user_log!(
                "VFS_MOUNT_PUBLISHED prefix={} vfs_local_cap={} sender_local_cap={} entries={} instance={}",
                prefix_str,
                cap,
                out.staged.map(|m| m.sender_local_cap).unwrap_or(0),
                table.len(),
                instance
            );
            if let Some(admin_send) = world.take_staged_admin(prefix) {
                let recorded = world.router.set_backend_admin(instance, admin_send);
                yarm_user_rt::user_log!(
                    "VFS_MOUNT_BACKEND_ADMIN prefix={} instance={} admin_send={} recorded={}",
                    prefix_str,
                    instance,
                    admin_send,
                    recorded as u8
                );
            }
            if world.self_send.load(core::sync::atomic::Ordering::SeqCst) != 0
                && let Some(lane) = world.start_lane_for(prefix, instance)
            {
                yarm_user_rt::user_log!(
                    "VFS_MOUNT_LANE prefix={} instance={} lane={}",
                    prefix_str,
                    instance,
                    lane
                );
            }
        }
        None => {
            yarm_user_rt::user_log!(
                "VFS_MOUNT_ADMIN_REFUSED op=commit sender_tid={} prefix={} status={} retained_cap={} retained_total={} retained_overflow={} handshake={:?}",
                client_id,
                prefix_str,
                out.status,
                out.retained_cap.unwrap_or(0),
                retained_len,
                overflow,
                out.handshake_fault
            );
        }
    }
    out.status
}

/// VFS-SESSION1 — the `BUSY` completion for `request` (a full lane, or a job whose mount
/// instance moved to another lane before it ran). STATX and OPENAT name no descriptor.
pub(crate) fn lane_busy_message(
    request: &yarm_user_rt::ipc::Message,
) -> Option<yarm_user_rt::ipc::Message> {
    use yarm_ipc_abi::vfs_abi::{VFS_OP_OPENAT, VFS_OP_STATX, VFS_STATUS_ERR_BUSY, VfsCompletion};
    let op = request.opcode;
    let fd = if op == VFS_OP_STATX || op == VFS_OP_OPENAT {
        0
    } else {
        yarm_user_rt::ipc::ReadWriteArgs::decode(request.as_slice())
            .map(|a| a.fd)
            .unwrap_or(0)
    };
    VfsCompletion::err(op, VFS_STATUS_ERR_BUSY, fd)
        .encode(&[])
        .and_then(|(b, n)| yarm_user_rt::ipc::Message::with_header(0, 0, 0, None, &b[..n]).ok())
}

/// VFS-SESSION1 — route `msg` to its lane and admit it, or answer it on the dispatcher.
fn dispatch(world: &'static super::lanes::World, msg: &yarm_user_rt::ipc::Message, reply_cap: u64) {
    use super::lanes::{Admission, Job, JobKind};
    let op = msg.opcode;
    let Some((session, caller_tid)) = super::lanes::caller_session(reply_cap) else {
        // The router's own answer to an unknown session.
        world.router.handle(
            &mut super::lanes::DispatcherIo { world },
            &world.mounts,
            msg,
            reply_cap,
        );
        return;
    };
    vp1_count!(SESSION_QUERIES);
    let Some(instance) = world.router.route_instance_for(&world.mounts, session, msg) else {
        world.router.handle_session(
            &mut super::lanes::DispatcherIo { world },
            &world.mounts,
            msg,
            reply_cap,
            session,
            caller_tid,
        );
        return;
    };
    let lane = world.lane_of(instance);
    let job = Job {
        generation: 0,
        kind: JobKind::Client,
        msg: *msg,
        reply_cap,
        session,
        caller_tid,
        instance,
    };
    if let Admission::Busy { lane } = super::lanes::admit(world, lane, job) {
        yarm_user_rt::user_log!(
            "VFS_LANE_BUSY op={} lane={} instance={} tgid={} status={}",
            op,
            lane,
            instance,
            session.thread_group_id,
            yarm_ipc_abi::vfs_abi::VFS_STATUS_ERR_BUSY
        );
        if let Some(reply) = lane_busy_message(msg) {
            vp1_count!(CLIENT_REPLIES);
            // SAFETY: the reply capability this dispatcher received the request with.
            // A refused busy answer is a refused client reply like any other: logged as one, so
            // every failed settled reply of VFS's has its `VFS_CLIENT_REPLY_REFUSED`.
            if let Err(err) = unsafe { yarm_user_rt::syscall::ipc_reply_settled(reply_cap, &reply) }
            {
                yarm_user_rt::user_log!(
                    "VFS_CLIENT_REPLY_REFUSED reply_cap={} err={:?}",
                    reply_cap,
                    err
                );
            }
        }
    }
}

pub fn run() {
    yarm_user_rt::user_log!("VFS_SRV_ENTRY");
    // VFS-PERF1: which trace this image carries, proven once per boot.
    yarm_user_rt::user_log!(
        "VFS_REQUEST_TRACE mode={}",
        if super::REQUEST_TRACE { "on" } else { "off" }
    );
    let mut vfs = FsService::with_backend(InMemoryBackend::new());
    let summary = run_request_loop(&mut vfs, b"/control-plane/vfs-probe").expect("vfs loop");

    yarm_user_rt::user_log!(
        "vfs request-loop ready: fd={}, dup_fd={}, epoll_fd={}, handled={}",
        summary.fd,
        summary.dup_fd,
        summary.epoll_fd,
        summary.handled
    );

    yarm_user_rt::user_log!("VFS_SRV_RESIDENT_WAIT_BEGIN");
    let ctx = yarm_user_rt::runtime::startup_context();
    let initramfs_send = ctx.service_extra_cap_0.unwrap_or(0);
    let devfs_send = ctx.service_extra_cap_1.unwrap_or(0);
    yarm_user_rt::user_log!(
        "VFS_ROUTE_INIT initramfs_send={} devfs_send={}",
        initramfs_send,
        devfs_send
    );

    let mut mount_table = super::mount_table::VfsMountTable::new();
    if initramfs_send != 0 {
        mount_table.register(b"/initramfs/", "initramfs", initramfs_send);
    }
    if devfs_send != 0 {
        mount_table.register(b"/dev/", "devfs", devfs_send);
    }
    yarm_user_rt::user_log!("VFS_MOUNT_TABLE_READY entries={}", mount_table.len());

    let Some(recv_cap) = ctx.process_manager_service_recv_ep else {
        yarm_user_rt::user_log!("VFS_SRV_NO_RECV_CAP_RESIDENT_YIELD");
        loop {
            let _ = yarm_user_rt::syscall::yield_now();
        }
    };
    yarm_user_rt::user_log!("VFS_SRV_RECV_CAP cap={}", recv_cap);
    let backend_reply_recv_cap = ctx.process_manager_reply_recv_cap.unwrap_or(recv_cap);
    yarm_user_rt::user_log!(
        "VFS_BACKEND_REPLY_CAP cap={} shared_with_main_recv={}",
        backend_reply_recv_cap,
        if backend_reply_recv_cap == recv_cap {
            1
        } else {
            0
        }
    );
    // VFS-CORRECT1B: the mount-admin endpoint (startup slot 17), provisioned by PM's spawn; its
    // only SEND capability went to the mount administrator.
    let admin_recv_cap = ctx.service_admin_recv_ep;
    yarm_user_rt::user_log!(
        "VFS_MOUNT_ADMIN_RECV_CAP present={} cap={}",
        admin_recv_cap.is_some() as u8,
        admin_recv_cap.unwrap_or(0)
    );
    #[cfg_attr(not(feature = "vfs-fd-witness"), allow(unused_mut))]
    let mut router = super::router::Router::new();
    #[cfg(feature = "vfs-fd-witness")]
    {
        router.fail_reply_path = Some(b"/ram/vc1c-failreply");
    }
    #[cfg(feature = "vfs-lifetime-witness")]
    {
        router.grant_injection_len = Some(300);
    }
    #[cfg(feature = "vfs-lifetime-nc-keep-relay")]
    {
        router.keep_relayed_grants = true;
    }
    let mut io = KernelRouterIo {
        backend_reply_recv_cap,
    };
    yarm_user_rt::user_log!(
        "VFS_FD_SPACE_READY max_descriptors={} max_per_session={} first_fd={} fail_reply_injection={}",
        yarm_fs_servers::common::fd_space::MAX_DESCRIPTORS,
        yarm_fs_servers::common::fd_space::MAX_FDS_PER_SESSION,
        yarm_fs_servers::common::fd_space::FIRST_CLIENT_FD,
        router.fail_reply_path.is_some() as u8
    );
    // VFS-SESSION1: the state the dispatcher and the lanes share, for the life of the process.
    let world: &'static super::lanes::World = alloc::boxed::Box::leak(alloc::boxed::Box::new(
        super::lanes::World::new(router, mount_table, admin_recv_cap),
    ));
    // Lanes start once the administrator gave VFS its own SEND capability (the lanes' wake);
    // until then every request is served here, synchronously, as before VFS-SESSION1. The
    // `vfs-nc-sync-router` control never starts them.
    let mut lanes_running = false;
    yarm_user_rt::user_log!(
        "VFS_SRV_BLOCKING_RECV_LOOP dispatch={}",
        if cfg!(feature = "vfs-nc-sync-router") {
            "sync_control"
        } else {
            "lanes_when_armed"
        }
    );

    loop {
        // Receive client request; recv_v2 opcode/payload are sourced from kernel
        // out-meta decode (no userspace raw-lane/opcode-prefix heuristics).
        let received = match unsafe { yarm_user_rt::syscall::ipc_recv_v2(recv_cap) } {
            Ok(Some(received)) => received,
            _ => {
                let _ = yarm_user_rt::syscall::yield_now();
                continue;
            }
        };
        let Some(client_reply_cap) = received.reply_cap else {
            // A lane's wake (from one of VFS's own threads) or a stray send: either way the
            // outboxes are drained below.
            if lanes_running {
                super::lanes::drain_outboxes(world);
            }
            continue;
        };
        let msg = received.message;
        #[cfg(feature = "vfs-perf-witness")]
        if vp1::answer(&msg, client_reply_cap, world.router.grant_releases_parked()) {
            continue;
        }
        vp1_count!(REQUESTS);

        vfs_trace!(
            "VFS_RECV_GOT_MSG opcode={} reply_cap={}",
            msg.opcode,
            client_reply_cap
        );
        let client_id = msg.sender_tid.0;

        // ── Mount administration — handled locally, never forwarded (VFS-CORRECT1B) ────────
        //
        // The retired numeric form (`VFS_OP_MOUNT_REGISTER`, a sender-local capability number in
        // the payload) is refused outright: it carries no authority. A commit is accepted only
        // for a mount staged through the admin endpoint by the same (kernel-authenticated)
        // sender; see `yarm_fs_servers::common::mount_admin`.
        if msg.opcode == yarm_ipc_abi::vfs_abi::VFS_OP_MOUNT_REGISTER {
            yarm_user_rt::user_log!(
                "VFS_MOUNT_ADMIN_REFUSED op=register sender_tid={} status={} reason=numeric_cap_is_not_authority",
                client_id,
                yarm_ipc_abi::vfs_abi::VFS_MOUNT_STATUS_ERR_PERMISSION
            );
            mount_admin_reply(
                client_reply_cap,
                yarm_ipc_abi::vfs_abi::VFS_MOUNT_STATUS_ERR_PERMISSION,
            );
            continue;
        }
        if msg.opcode == yarm_ipc_abi::vfs_abi::VFS_OP_MOUNT_COMMIT {
            let job = super::lanes::Job {
                generation: 0,
                kind: super::lanes::JobKind::MountCommit,
                msg,
                reply_cap: client_reply_cap,
                session: yarm_fs_servers::common::fd_space::SessionId {
                    thread_group_id: 0,
                    incarnation: 0,
                },
                caller_tid: client_id,
                instance: 0,
            };
            // VFS-SESSION1: arm the lanes BEFORE the first handshake. The administrator's
            // self-SEND capability may be queued on the admin endpoint; once it is in, lane 0
            // starts on VFS's reply endpoint and makes this and every later handshake, so that
            // endpoint is only ever one thread's (the dispatcher never calls through it).
            if !lanes_running && !cfg!(feature = "vfs-nc-sync-router") {
                if let Some(admin_recv) = world.admin_recv {
                    world
                        .admin
                        .with_lock(|a| drain_mount_admin_endpoint(admin_recv, a, world));
                }
                if world.self_send.load(core::sync::atomic::Ordering::SeqCst) != 0
                    && super::lanes::spawn_lane(world, 0, backend_reply_recv_cap)
                {
                    lanes_running = true;
                    yarm_user_rt::user_log!(
                        "VFS_DISPATCH_MODE mode=lanes lane0_reply_ep={} self_send={}",
                        backend_reply_recv_cap,
                        world.self_send.load(core::sync::atomic::Ordering::SeqCst)
                    );
                }
            }
            if lanes_running {
                // The handshake is a backend call: lane 0 makes it, never the dispatcher.
                if let super::lanes::Admission::Busy { .. } = super::lanes::admit(world, 0, job) {
                    mount_admin_reply(
                        client_reply_cap,
                        yarm_ipc_abi::vfs_abi::VFS_MOUNT_STATUS_ERR_BACKEND,
                    );
                }
                super::lanes::drain_outboxes(world);
            } else {
                let mut handshake = MountHandshakeIo {
                    reply_recv_cap: backend_reply_recv_cap,
                };
                let status = commit_mount(world, &mut handshake, &job);
                mount_admin_reply(client_reply_cap, status);
            }
            continue;
        }

        // ── Everything else: the router (VFS-CORRECT1C) ───────────────────────────────────
        //
        // The caller's session comes from the kernel (NR 21), the client fd namespace is VFS's
        // own, paths are canonicalized once, and the backend sees only its own handles.
        if lanes_running {
            dispatch(world, &msg, client_reply_cap);
            super::lanes::drain_outboxes(world);
        } else {
            world
                .router
                .handle(&mut io, &world.mounts, &msg, client_reply_cap);
        }
    }
}

#[cfg(all(test, feature = "legacy-tests"))]
mod tests {
    use super::*;
    use yarm::kernel::boot::Bootstrap;
    use yarm::std::thread;
    use yarm_fs_servers::devfs::{DEV_CONSOLE_PATH_PTR, DEV_NULL_PATH_PTR, DevFsBackend};
    use yarm_fs_servers::initramfs::{INITRAMFS_BOOT_MARKER_PATH_PTR, InitramfsBackend};
    use yarm_fs_servers::ramfs::RamFsBackend;

    fn setup_ipc_caps(kernel: &mut KernelState) -> (CapId, CapId, CapId, CapId) {
        let (_, client_send_cap, server_recv_cap) =
            map_kernel_ipc_err(kernel.create_endpoint(8)).expect("req endpoint");
        let (_, server_send_cap, client_recv_cap) =
            map_kernel_ipc_err(kernel.create_endpoint(8)).expect("rep endpoint");
        (
            client_send_cap,
            server_recv_cap,
            server_send_cap,
            client_recv_cap,
        )
    }

    fn run_with_large_stack<F>(f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let handle = thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(f)
            .expect("spawn large-stack test thread");
        handle.join().expect("join large-stack test thread");
    }

    fn with_kernel_roundtrip<B, F>(backend: B, f: F)
    where
        B: VfsBackend,
        F: FnOnce(&mut KernelState, &mut FsService<B>, CapId, CapId, CapId, CapId),
    {
        let mut kernel = Bootstrap::init().expect("kernel init");
        let (client_send, server_recv, server_send, client_recv) = setup_ipc_caps(&mut kernel);
        let mut vfs = FsService::with_backend(backend);
        f(
            &mut kernel,
            &mut vfs,
            client_send,
            server_recv,
            server_send,
            client_recv,
        );
    }

    #[test]
    fn vfs_request_loop_entrypoint_opens_one_fd() {
        let mut vfs = FsService::with_backend(InMemoryBackend::new());
        let summary = run_request_loop(&mut vfs, 0x1010).expect("loop");

        assert_eq!(summary.fd, 3);
        assert_eq!(summary.dup_fd, 4);
        assert_eq!(summary.epoll_fd, 5);
        assert_eq!(summary.handled, 15);
    }

    #[test]
    fn vfs_request_loop_can_roundtrip_over_kernel_ipc() {
        run_with_large_stack(|| {
            let mut kernel = Bootstrap::init().expect("kernel init");
            let mut vfs = FsService::with_backend(InMemoryBackend::new());
            let summary =
                run_request_loop_over_kernel_ipc(&mut kernel, &mut vfs, 0x1010).expect("loop");

            assert_eq!(summary.fd, 3);
            assert_eq!(summary.dup_fd, 4);
            assert_eq!(summary.epoll_fd, 5);
            assert_eq!(summary.handled, 15);
        });
    }

    #[test]
    #[ignore = "stack-heavy vfs integration path overflows in hosted-dev unit-test harness"]
    fn vfs_roundtrip_timed_recv_deadline_times_out_when_queue_empty() {
        let mut kernel = Bootstrap::init().expect("kernel init");
        let (_, _client_send_cap, server_recv_cap) =
            map_kernel_ipc_err(kernel.create_endpoint(8)).expect("req endpoint");

        let timed =
            kernel.ipc_recv_with_deadline(server_recv_cap, VFS_ROUNDTRIP_RECV_TIMEOUT_TICKS);
        assert_eq!(timed, Ok(None));
    }

    #[test]
    #[ignore = "stack-heavy vfs integration path overflows in hosted-dev unit-test harness"]
    fn vfs_roundtrip_accepts_explicit_zero_tick_recv_budget_when_messages_are_queued() {
        let mut kernel = Bootstrap::init().expect("kernel init");
        let (client_send, server_recv, server_send, client_recv) = setup_ipc_caps(&mut kernel);
        let mut vfs = FsService::with_backend(InMemoryBackend::new());
        let reply = roundtrip_ipc_with_budget(
            &mut kernel,
            &mut vfs,
            client_send,
            server_recv,
            server_send,
            client_recv,
            openat_inline_message(0, path_bytes_from_id(0x4444).unwrap_or(b"/invalid"), 0, 0)
                .expect("open"),
            0,
        )
        .expect("roundtrip");
        assert_eq!(
            VfsReply::from_opcode_payload_checked(reply.opcode, reply.as_slice())
                .map_err(|_| VfsError::Malformed)
                .expect("decode"),
            VfsReply::OpenAtFd(3)
        );
    }

    #[test]
    fn vfs_source_guardrail_blocks_legacy_blocking_ipc_recv_regression() {
        let src = include_str!("service.rs");
        let legacy_call = ["kernel", ".ipc_recv", "("].concat();
        assert!(
            src.contains("ipc_recv_with_deadline("),
            "phase6 migration requires timed receive path in vfs service"
        );
        assert!(
            src.contains("ipc_reply("),
            "phase6 migration requires reply-cap call/reply path in vfs service"
        );
        assert!(
            !src.contains(legacy_call.as_str()),
            "legacy blocking ipc_recv path is deprecated for migrated vfs control-plane flow"
        );
    }

    #[test]
    #[ignore = "stack-heavy vfs integration path overflows in hosted-dev unit-test harness"]
    fn vfs_run_with_kernel_ipc_bootstraps_server_loop() {
        let mut kernel = Bootstrap::init().expect("kernel init");
        let summary = run_with_kernel_ipc(&mut kernel, 0x1010).expect("loop");
        assert_eq!(summary.fd, 3);
        assert_eq!(summary.dup_fd, 4);
        assert_eq!(summary.epoll_fd, 5);
        assert_eq!(summary.handled, 15);
    }

    #[test]
    #[ignore = "stack-heavy vfs integration path overflows in hosted-dev unit-test harness"]
    fn devfs_and_ramfs_conformance_roundtrip_over_kernel_ipc() {
        let mut kernel = Bootstrap::init().expect("kernel init");
        let (client_send, server_recv, server_send, client_recv) = setup_ipc_caps(&mut kernel);

        let mut devfs = FsService::with_backend(DevFsBackend::default());
        let open_dev = roundtrip_ipc(
            &mut kernel,
            &mut devfs,
            client_send,
            server_recv,
            server_send,
            client_recv,
            openat_inline_message(
                0,
                path_bytes_from_id(DEV_NULL_PATH_PTR).unwrap_or(b"/invalid"),
                0,
                0,
            )
            .expect("open msg"),
        )
        .expect("open devfs");
        let dev_fd = decode_fd_reply(open_dev).expect("fd");
        let write_dev = roundtrip_ipc(
            &mut kernel,
            &mut devfs,
            client_send,
            server_recv,
            server_send,
            client_recv,
            write_message(ReadWriteRequest {
                fd: dev_fd,
                buf_ptr: 0,
                len: 9,
            })
            .expect("write msg"),
        )
        .expect("write devfs");
        assert_eq!(
            VfsReply::from_opcode_payload_checked(write_dev.opcode, write_dev.as_slice())
                .expect("decode"),
            VfsReply::WriteLen(9)
        );

        let mut ramfs = FsService::with_backend(RamFsBackend::new());
        let open_ram = roundtrip_ipc(
            &mut kernel,
            &mut ramfs,
            client_send,
            server_recv,
            server_send,
            client_recv,
            openat_inline_message(0, path_bytes_from_id(0xABCD).unwrap_or(b"/invalid"), 0, 0)
                .expect("open msg"),
        )
        .expect("open ramfs");
        let ram_fd = decode_fd_reply(open_ram).expect("fd");
        let read_ram = roundtrip_ipc(
            &mut kernel,
            &mut ramfs,
            client_send,
            server_recv,
            server_send,
            client_recv,
            read_message(ReadWriteRequest {
                fd: ram_fd,
                buf_ptr: 0,
                len: 4,
            })
            .expect("read msg"),
        )
        .expect("read ramfs");
        assert_eq!(
            VfsReply::from_opcode_payload_checked(read_ram.opcode, read_ram.as_slice())
                .expect("decode"),
            VfsReply::ReadLen(0)
        );
    }

    #[test]
    fn initramfs_write_rejection_roundtrips_over_kernel_ipc() {
        run_with_large_stack(|| {
            with_kernel_roundtrip(
                InitramfsBackend::new(4096),
                |kernel, initramfs, client_send, server_recv, server_send, client_recv| {
                    let open = roundtrip_ipc(
                        kernel,
                        initramfs,
                        client_send,
                        server_recv,
                        server_send,
                        client_recv,
                        openat_inline_message(
                            0,
                            path_bytes_from_id(INITRAMFS_BOOT_MARKER_PATH_PTR)
                                .unwrap_or(b"/invalid"),
                            0,
                            0,
                        )
                        .expect("open msg"),
                    )
                    .expect("open initramfs");
                    let fd = decode_fd_reply(open).expect("fd");
                    let write = roundtrip_ipc(
                        kernel,
                        initramfs,
                        client_send,
                        server_recv,
                        server_send,
                        client_recv,
                        write_message(ReadWriteRequest {
                            fd,
                            buf_ptr: 0,
                            len: 1,
                        })
                        .expect("write msg"),
                    );
                    assert_eq!(write, Err(VfsError::Unsupported));
                },
            );
        });
    }

    #[test]
    fn backend_semantics_matrix_roundtrips_over_kernel_ipc() {
        run_with_large_stack(|| {
            // DevFS: null reads as 0 and console writes echo length.
            with_kernel_roundtrip(
                DevFsBackend::default(),
                |kernel, devfs, client_send, server_recv, server_send, client_recv| {
                    let dev_null_fd = decode_fd_reply(
                        roundtrip_ipc(
                            kernel,
                            devfs,
                            client_send,
                            server_recv,
                            server_send,
                            client_recv,
                            openat_inline_message(
                                0,
                                path_bytes_from_id(DEV_NULL_PATH_PTR).unwrap_or(b"/invalid"),
                                0,
                                0,
                            )
                            .expect("open null"),
                        )
                        .expect("open null reply"),
                    )
                    .expect("decode fd");
                    let dev_null_read = roundtrip_ipc(
                        kernel,
                        devfs,
                        client_send,
                        server_recv,
                        server_send,
                        client_recv,
                        read_message(ReadWriteRequest {
                            fd: dev_null_fd,
                            buf_ptr: 0,
                            len: 128,
                        })
                        .expect("read null"),
                    )
                    .expect("read null reply");
                    assert_eq!(
                        VfsReply::from_opcode_payload_checked(
                            dev_null_read.opcode,
                            dev_null_read.as_slice()
                        )
                        .expect("decode"),
                        VfsReply::ReadLen(0)
                    );

                    let dev_console_fd = decode_fd_reply(
                        roundtrip_ipc(
                            kernel,
                            devfs,
                            client_send,
                            server_recv,
                            server_send,
                            client_recv,
                            openat_inline_message(
                                0,
                                path_bytes_from_id(DEV_CONSOLE_PATH_PTR).unwrap_or(b"/invalid"),
                                0,
                                0,
                            )
                            .expect("open console"),
                        )
                        .expect("open console reply"),
                    )
                    .expect("decode fd");
                    let dev_console_write = roundtrip_ipc(
                        kernel,
                        devfs,
                        client_send,
                        server_recv,
                        server_send,
                        client_recv,
                        write_message(ReadWriteRequest {
                            fd: dev_console_fd,
                            buf_ptr: 0,
                            len: 17,
                        })
                        .expect("write console"),
                    )
                    .expect("write console reply");
                    assert_eq!(
                        VfsReply::from_opcode_payload_checked(
                            dev_console_write.opcode,
                            dev_console_write.as_slice(),
                        )
                        .expect("decode"),
                        VfsReply::WriteLen(17)
                    );
                },
            );

            // RamFS: write then statx reflects non-zero encoded metadata.
            with_kernel_roundtrip(
                RamFsBackend::new(),
                |kernel, ramfs, client_send, server_recv, server_send, client_recv| {
                    let ram_fd = decode_fd_reply(
                        roundtrip_ipc(
                            kernel,
                            ramfs,
                            client_send,
                            server_recv,
                            server_send,
                            client_recv,
                            openat_inline_message(
                                0,
                                path_bytes_from_id(0xCAFE).unwrap_or(b"/invalid"),
                                0,
                                0,
                            )
                            .expect("open ramfs"),
                        )
                        .expect("open ramfs reply"),
                    )
                    .expect("decode fd");
                    let _ = roundtrip_ipc(
                        kernel,
                        ramfs,
                        client_send,
                        server_recv,
                        server_send,
                        client_recv,
                        write_message(ReadWriteRequest {
                            fd: ram_fd,
                            buf_ptr: 0,
                            len: 64,
                        })
                        .expect("write ramfs"),
                    )
                    .expect("write ramfs reply");
                    let ram_stat = roundtrip_ipc(
                        kernel,
                        ramfs,
                        client_send,
                        server_recv,
                        server_send,
                        client_recv,
                        statx_inline_message(
                            0,
                            path_bytes_from_id(0xCAFE).unwrap_or(b"/invalid"),
                            0,
                            0,
                        )
                        .expect("stat ramfs"),
                    )
                    .expect("stat ramfs reply");
                    assert!(
                        VfsReply::from_opcode_payload_checked(ram_stat.opcode, ram_stat.as_slice())
                            .expect("decode")
                            .as_u64()
                            > 0
                    );
                },
            );

            // Initramfs: read succeeds (bounded by file length) and write is rejected.
            with_kernel_roundtrip(
                InitramfsBackend::new(4096),
                |kernel, initramfs, client_send, server_recv, server_send, client_recv| {
                    let init_fd = decode_fd_reply(
                        roundtrip_ipc(
                            kernel,
                            initramfs,
                            client_send,
                            server_recv,
                            server_send,
                            client_recv,
                            openat_inline_message(
                                0,
                                path_bytes_from_id(INITRAMFS_BOOT_MARKER_PATH_PTR)
                                    .unwrap_or(b"/invalid"),
                                0,
                                0,
                            )
                            .expect("open init"),
                        )
                        .expect("open init reply"),
                    )
                    .expect("decode fd");
                    let init_read = roundtrip_ipc(
                        kernel,
                        initramfs,
                        client_send,
                        server_recv,
                        server_send,
                        client_recv,
                        read_message(ReadWriteRequest {
                            fd: init_fd,
                            buf_ptr: 0,
                            len: 8192,
                        })
                        .expect("read init"),
                    )
                    .expect("read init reply");
                    assert_eq!(
                        VfsReply::from_opcode_payload_checked(
                            init_read.opcode,
                            init_read.as_slice()
                        )
                        .expect("decode"),
                        VfsReply::ReadLen(4096)
                    );
                    let init_write = roundtrip_ipc(
                        kernel,
                        initramfs,
                        client_send,
                        server_recv,
                        server_send,
                        client_recv,
                        write_message(ReadWriteRequest {
                            fd: init_fd,
                            buf_ptr: 0,
                            len: 1,
                        })
                        .expect("write init"),
                    );
                    assert_eq!(init_write, Err(VfsError::Unsupported));
                },
            );
        });
    }
}
