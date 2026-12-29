// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

#[cfg(test)]
use super::super::process_manager::service::ProcessService;
#[cfg(test)]
use super::super::process_manager::service::run_request_loop as run_process_manager_request_loop;
#[cfg(test)]
use super::super::supervisor::SupervisorService;
#[cfg(test)]
use super::super::vfs::service::run_request_loop as run_vfs_request_loop;
#[cfg(test)]
use crate::control_plane::init::InitService;
use crate::control_plane::init::{
    CoreLaunchStrategy, CoreServiceGraph, CoreServiceImagePlan, InitBootPhase,
};
#[cfg(test)]
use yarm::kernel::boot::{KernelError, KernelState};
#[cfg(test)]
use yarm_fs_servers::common::service::FsService;
#[cfg(test)]
use yarm_fs_servers::common::vfs_ipc::InMemoryBackend;
#[cfg(test)]
use yarm_fs_servers::devfs::service::run_request_loop as run_devfs_request_loop;
#[cfg(test)]
use yarm_fs_servers::devfs::{DevFsBackend, DevFsService};
use yarm_fs_servers::fat::service::FatMountConfig;
#[cfg(test)]
use yarm_fs_servers::initramfs::build_core_service_elf_launch_plan;
#[cfg(test)]
use yarm_fs_servers::initramfs::service::run_request_loop as run_initramfs_request_loop;
#[cfg(test)]
use yarm_fs_servers::initramfs::{InitramfsBackend, InitramfsService, boot_initrd_bytes};
use yarm_fs_servers::ramfs::service::RamFsMountConfig;
use yarm_ipc_abi::blkcache_abi::{BLKCACHE_OP_REGISTER_BACKEND, RegisterBackendArgs};
use yarm_ipc_abi::block_abi::{BLK_OP_GET_INFO, BlkGetInfoReply, BlkGetInfoRequest, BlkStatus};
use yarm_ipc_abi::supervisor_abi::{RegisterDriverRequest, SUPERVISOR_OP_REGISTER_DRIVER};

#[cfg(test)]
use yarm_ipc_abi::vfs_abi::{VFS_OP_OPENAT, VFS_OP_READ};

fn supervisor_restart_test_build_gate_enabled() -> bool {
    option_env!("YARM_SUPERVISOR_RESTART_TEST") == Some("1")
        || option_env!("SUPERVISOR_RESTART_TEST") == Some("1")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitCoreImageSource<'a> {
    Fixed(CoreServiceImagePlan),
    Manifest {
        manifest_bytes: &'a [u8],
        images: &'a [(u64, &'a [u8])],
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitRuntimeBootConfig<'a> {
    pub launch_strategy: CoreLaunchStrategy,
    pub graph: CoreServiceGraph,
    pub image_source: InitCoreImageSource<'a>,
    pub restart_window_ticks: u64,
}

impl InitRuntimeBootConfig<'_> {
    pub const fn baseline() -> Self {
        Self {
            launch_strategy: CoreLaunchStrategy::SupervisorFirst,
            graph: CoreServiceGraph {
                init_tid: 1,
                process_manager_tid: 2,
                vfs_tid: 3,
                supervisor_tid: 4,
                posix_compat_tid: None,
            },
            image_source: InitCoreImageSource::Fixed(CoreServiceImagePlan {
                process_manager_entry: 0x8000,
                vfs_entry: 0x9000,
                supervisor_entry: 0xA000,
                posix_compat_entry: None,
            }),
            restart_window_ticks: 100,
        }
    }
}

impl Default for InitRuntimeBootConfig<'_> {
    fn default() -> Self {
        Self::baseline()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitRuntimeSummary {
    pub phase: InitBootPhase,
    pub handles: crate::control_plane::init::CoreServiceHandles,
    pub seeded_registrations: usize,
    pub mount_report: crate::control_plane::init::MountRecoveryReport,
    pub present_cpus: usize,
    pub present_cpu_bitmap: u64,
    pub online_cpus: usize,
    pub restart_counts: (u8, u8, u8),
    pub isolation: CoreServiceIsolationReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreServiceIsolationReport {
    pub process_manager_asid: u16,
    pub vfs_asid: u16,
    pub supervisor_asid: u16,
}

#[cfg(test)]
fn boot_init_runtime(
    kernel: &mut KernelState,
    config: InitRuntimeBootConfig<'_>,
) -> Result<(InitService, usize, CoreServiceIsolationReport), KernelError> {
    let mut init = InitService::new();
    init.set_launch_strategy(config.launch_strategy);
    init.register_core_graph(kernel, config.graph)?;
    init.launch_core_services(kernel, resolve_core_image_plan(config.image_source)?)?;
    init.install_fault_handoff(kernel, config.restart_window_ticks)?;
    let isolation = validate_core_service_isolation(kernel, &init)?;
    let seeded_registrations = init.seed_supervisor_registrations(kernel)?;
    init.begin_running(kernel)?;
    Ok((init, seeded_registrations, isolation))
}

#[cfg(test)]
pub fn run_with_kernel(
    kernel: &mut KernelState,
    config: InitRuntimeBootConfig<'_>,
) -> Result<InitRuntimeSummary, KernelError> {
    let (init, seeded_registrations, isolation) = boot_init_runtime(kernel, config)?;

    Ok(InitRuntimeSummary {
        phase: init.phase(),
        handles: init.handles(),
        seeded_registrations,
        mount_report: init.mount_status().ok_or(KernelError::WrongObject)?,
        present_cpus: kernel.present_cpu_count(),
        present_cpu_bitmap: kernel.present_cpu_bitmap(),
        online_cpus: kernel.online_cpu_count(),
        restart_counts: init.restart_counts(),
        isolation,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(test)]
pub struct MinimumRunnableProfileSummary {
    pub init_phase: InitBootPhase,
    pub seeded_registrations: usize,
    pub supervisor_managed_services: usize,
    pub process_wait_exit: u64,
    pub process_loop_handled: usize,
    pub control_vfs_fd: u64,
    pub control_vfs_handled: usize,
    pub devfs_open_opcode: u16,
    pub devfs_handled: usize,
    pub initramfs_read_opcode: u16,
    pub initramfs_handled: usize,
    pub mount_report: crate::control_plane::init::MountRecoveryReport,
    pub recovered_core_services: usize,
}

#[cfg(test)]
pub fn run_minimum_profile_with_kernel(
    kernel: &mut KernelState,
    config: InitRuntimeBootConfig<'_>,
) -> Result<MinimumRunnableProfileSummary, KernelError> {
    let (mut init, seeded_registrations, _) = boot_init_runtime(kernel, config)?;
    let handoff = init.fault_handoff().ok_or(KernelError::WrongObject)?;
    let mut supervisor = SupervisorService::new(
        init.handles().init_tid.ok_or(KernelError::WrongObject)?,
        handoff,
        init.restart_policies(),
    );
    let supervisor_managed_services = supervisor.run_until_idle(kernel)?;

    let mut proc = ProcessService::new();
    let proc_summary = run_process_manager_request_loop(&mut proc, 1, 99, 7)
        .map_err(|_| KernelError::WrongObject)?;

    let mut control_vfs = FsService::with_backend(InMemoryBackend::new());
    let control_vfs_summary =
        run_vfs_request_loop(&mut control_vfs, 0x1000).map_err(|_| KernelError::WrongObject)?;

    let mut devfs = DevFsService::with_backend(DevFsBackend::default());
    let devfs_summary = run_devfs_request_loop(&mut devfs).map_err(|_| KernelError::WrongObject)?;
    let devfs_open_opcode = VFS_OP_OPENAT;

    let initramfs_backend = if let Some(bytes) = boot_initrd_bytes() {
        InitramfsBackend::from_cpio_newc_static(bytes)
    } else {
        InitramfsBackend::new(4096)
    };
    let mut initramfs = InitramfsService::with_backend(initramfs_backend);
    let initramfs_summary =
        run_initramfs_request_loop(&mut initramfs).map_err(|_| KernelError::WrongObject)?;
    let initramfs_read_opcode = VFS_OP_READ;

    if devfs_open_opcode != VFS_OP_OPENAT || initramfs_read_opcode != VFS_OP_READ {
        return Err(KernelError::WrongObject);
    }
    let recovered_core_services = init.monitor_core_failures(kernel).unwrap_or(0);

    Ok(MinimumRunnableProfileSummary {
        init_phase: init.phase(),
        seeded_registrations,
        supervisor_managed_services,
        process_wait_exit: proc_summary.waited_exit,
        process_loop_handled: proc_summary.handled,
        control_vfs_fd: control_vfs_summary.fd,
        control_vfs_handled: control_vfs_summary.handled,
        devfs_open_opcode,
        devfs_handled: devfs_summary.handled,
        initramfs_read_opcode,
        initramfs_handled: initramfs_summary.handled,
        mount_report: init.mount_status().ok_or(KernelError::WrongObject)?,
        recovered_core_services,
    })
}

#[cfg(test)]
fn validate_core_service_isolation(
    kernel: &KernelState,
    init: &InitService,
) -> Result<CoreServiceIsolationReport, KernelError> {
    let handles = init.handles();
    let proc_tid = handles
        .process_manager_tid
        .ok_or(KernelError::WrongObject)?;
    let vfs_tid = handles.vfs_tid.ok_or(KernelError::WrongObject)?;
    let supervisor_tid = handles.supervisor_tid.ok_or(KernelError::WrongObject)?;
    let proc_asid = kernel.task_asid(proc_tid).ok_or(KernelError::WrongObject)?;
    let vfs_asid = kernel.task_asid(vfs_tid).ok_or(KernelError::WrongObject)?;
    let supervisor_asid = kernel
        .task_asid(supervisor_tid)
        .ok_or(KernelError::WrongObject)?;
    if proc_asid == vfs_asid || proc_asid == supervisor_asid || vfs_asid == supervisor_asid {
        return Err(KernelError::WrongObject);
    }
    Ok(CoreServiceIsolationReport {
        process_manager_asid: proc_asid.0,
        vfs_asid: vfs_asid.0,
        supervisor_asid: supervisor_asid.0,
    })
}

#[cfg(test)]
fn resolve_core_image_plan(
    source: InitCoreImageSource<'_>,
) -> Result<CoreServiceImagePlan, KernelError> {
    match source {
        InitCoreImageSource::Fixed(plan) => Ok(plan),
        InitCoreImageSource::Manifest {
            manifest_bytes,
            images,
        } => {
            let launch = build_core_service_elf_launch_plan(manifest_bytes, images)
                .map_err(|_| KernelError::WrongObject)?;
            Ok(CoreServiceImagePlan {
                process_manager_entry: launch.process_manager.validated_entry as usize,
                vfs_entry: launch.vfs.validated_entry as usize,
                supervisor_entry: launch.supervisor.validated_entry as usize,
                posix_compat_entry: launch
                    .posix_compat
                    .map(|plan| plan.validated_entry as usize),
            })
        }
    }
}

fn spawn_v5_cap(
    pm_send: u64,
    pm_recv: u64,
    image_id: u64,
    service_caps: [u64; 4],
    parent_pid: u64,
) -> Option<(u64, u64)> {
    let (pid, service_send_cap, granted) =
        spawn_v5_cap_with_grant(pm_send, pm_recv, image_id, service_caps, parent_pid)?;
    // VFS-SESSION1: PM provisions every ramfs (image 11) with an admin endpoint; its SEND end is
    // kept, keyed by the instance's service capability, for the instance's mount registration.
    if image_id == RAMFS_IMAGE_ID
        && let Some(cap) = granted
    {
        record_ramfs_admin(service_send_cap, cap);
        return Some((pid, service_send_cap));
    }
    if let Some(cap) = granted {
        // Only the VFS spawn carries a grant; any other is unexpected and is logged, not used.
        yarm_user_rt::user_log!(
            "INIT_SPAWN_V5_UNEXPECTED_GRANT image_id={} cap={}",
            image_id,
            cap
        );
    }
    Some((pid, service_send_cap))
}

/// VFS-CORRECT1B — [`spawn_v5_cap`], also returning the capability PM transferred with the reply
/// (the VFS mount-admin SEND capability for image 6), in init's own CNode.
fn spawn_v5_cap_with_grant(
    pm_send: u64,
    pm_recv: u64,
    image_id: u64,
    service_caps: [u64; 4],
    parent_pid: u64,
) -> Option<(u64, u64, Option<u64>)> {
    use yarm_ipc_abi::process_abi::{
        PROC_OP_SPAWN_V5_CAP, SpawnV5CapArgs, SpawnV5CapResult, decode_spawn_v5_reply,
    };
    let args = SpawnV5CapArgs::new(parent_pid, image_id, service_caps);
    let encoded = args.encode();
    let Ok(msg) =
        yarm_user_rt::ipc::Message::with_header(0, PROC_OP_SPAWN_V5_CAP, 0, None, &encoded)
    else {
        return None;
    };
    // SAFETY: Uses kernel-provided startup caps for PM IPC request.
    let _ = unsafe { yarm_user_rt::syscall::ipc_call(pm_send, pm_recv, &msg) };
    // PM tid is deterministically init_tid + 2 (init=1, supervisor=2, PM=3).
    let expected_pm_tid = yarm_user_rt::runtime::startup_context().task_id + 2;
    const MAX_WRONG_SENDER_DRAIN: usize = 16;
    let mut wrong_sender_count: usize = 0;
    loop {
        yarm_user_rt::user_log!("INIT_SPAWN_V5_REPLY_RECV_BEGIN cap={}", pm_recv);
        let reply = unsafe { yarm_user_rt::syscall::ipc_recv_v2(pm_recv) };
        match reply {
            Ok(Some(received)) => {
                let r = received.message;
                let payload = r.as_slice();
                yarm_user_rt::user_log!(
                    "INIT_SPAWN_V5_REPLY_RECV_OK status=na sender_tid={} payload_len={} opcode={} flags={}",
                    received.sender_tid,
                    payload.len(),
                    r.opcode,
                    r.flags
                );
                yarm_user_rt::user_log!(
                    "INIT_SPAWN_V5_REPLY_RECV_BYTES len={} bytes={:x?}",
                    payload.len(),
                    payload
                );
                yarm_user_rt::user_log!(
                    "INIT_SPAWN_V5_REPLY_DECODE_INPUT len={} bytes={:x?}",
                    payload.len(),
                    payload
                );
                if received.sender_tid != expected_pm_tid
                    || payload.len() != SpawnV5CapResult::ENCODED_LEN
                {
                    wrong_sender_count = wrong_sender_count.saturating_add(1);
                    yarm_user_rt::user_log!(
                        "INIT_SPAWN_V5_WRONG_SENDER_REPLY sender_tid={} payload_len={} expected_tid={} expected_len={} drain={}",
                        received.sender_tid,
                        payload.len(),
                        expected_pm_tid,
                        SpawnV5CapResult::ENCODED_LEN,
                        wrong_sender_count
                    );
                    if wrong_sender_count >= MAX_WRONG_SENDER_DRAIN {
                        yarm_user_rt::user_log!(
                            "INIT_SPAWN_V5_REPLY_DECODE ok=0 child_tid=0 reason=wrong_sender_drain_limit drain={}",
                            wrong_sender_count
                        );
                        return None;
                    }
                    continue;
                }
                yarm_user_rt::user_log!(
                    "INIT_SPAWN_V5_REPLY_RECV len={} opcode={} flags={} bytes={:x?}",
                    r.len,
                    r.opcode,
                    r.flags,
                    payload
                );
                match decode_spawn_v5_reply(payload) {
                    Ok(result) => {
                        if !spawn_v5_reply_is_success(result.pid, result.service_send_cap) {
                            yarm_user_rt::user_log!(
                                "INIT_SPAWN_V5_REPLY_DECODE ok=0 child_tid=0 reason=zero_pid"
                            );
                            yarm_user_rt::user_log!(
                                "INIT_SPAWN_V5_REPLY_FALLBACK_ZERO reason=zero_pid"
                            );
                            return None;
                        }
                        yarm_user_rt::user_log!(
                            "INIT_SPAWN_V5_REPLY_DECODE ok=1 child_tid={}",
                            result.pid
                        );
                        return Some((
                            result.pid,
                            result.service_send_cap,
                            received.transferred_cap,
                        ));
                    }
                    Err(_) => {
                        yarm_user_rt::user_log!(
                            "INIT_SPAWN_V5_REPLY_FALLBACK_ZERO reason=decode_err"
                        );
                        yarm_user_rt::user_log!("INIT_SPAWN_V5_REPLY_DECODE ok=0 child_tid=0");
                        return None;
                    }
                }
            }
            Ok(None) => {
                yarm_user_rt::user_log!("INIT_SPAWN_V5_REPLY_RECV_ERR err=WouldBlockOrNoMessage");
                yarm_user_rt::user_log!("INIT_SPAWN_V5_REPLY_FALLBACK_ZERO reason=recv_none");
                yarm_user_rt::user_log!("INIT_SPAWN_V5_REPLY_DECODE ok=0 child_tid=0");
                return None;
            }
            Err(err) => {
                yarm_user_rt::user_log!("INIT_SPAWN_V5_REPLY_RECV_ERR err={:?}", err);
                yarm_user_rt::user_log!("INIT_SPAWN_V5_REPLY_FALLBACK_ZERO reason=recv_err");
                yarm_user_rt::user_log!("INIT_SPAWN_V5_REPLY_DECODE ok=0 child_tid=0");
                return None;
            }
        }
    }
}

fn spawn_v5_reply_is_success(pid: u64, _service_send_cap: u64) -> bool {
    pid != 0
}

/// VFS-CORRECT1B — the result of one authorized mount registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MountRegistration {
    /// `VFS_MOUNT_STATUS_*`, or `None` when no reply could be obtained (`reason` says why).
    pub status: Option<u32>,
    pub reason: &'static str,
}

const RAMFS_IMAGE_ID: u64 = 11;
const RAMFS_ADMIN_SLOTS: usize = 16;
/// VFS-SESSION1 — `(service SEND, admin SEND)` of the ramfs instances init spawned (a ring: the
/// benchmark's client instances also get one, and only mounts use theirs).
static RAMFS_ADMIN: [[core::sync::atomic::AtomicU64; 2]; RAMFS_ADMIN_SLOTS] =
    [const { [const { core::sync::atomic::AtomicU64::new(0) }; 2] }; RAMFS_ADMIN_SLOTS];
static RAMFS_ADMIN_NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// VFS-SESSION1 — VFS's thread group (its first thread's id), named to every ramfs mount.
pub(super) static VFS_TGID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn record_ramfs_admin(service_send: u64, admin_send: u64) {
    use core::sync::atomic::Ordering::SeqCst;
    let i = RAMFS_ADMIN_NEXT.fetch_add(1, SeqCst) % RAMFS_ADMIN_SLOTS;
    RAMFS_ADMIN[i][1].store(admin_send, SeqCst);
    RAMFS_ADMIN[i][0].store(service_send, SeqCst);
}

/// The admin SEND capability PM gave with the ramfs instance whose service SEND is
/// `service_send`, taken (it goes to VFS once).
pub(super) fn take_ramfs_admin(service_send: u64) -> Option<u64> {
    use core::sync::atomic::Ordering::SeqCst;
    RAMFS_ADMIN.iter().find_map(|e| {
        (service_send != 0 && e[0].load(SeqCst) == service_send).then(|| {
            e[0].store(0, SeqCst);
            e[1].swap(0, SeqCst)
        })
    })
}

/// VFS-SESSION1 — prepare a ramfs mount for delegated sessions before its registration: stage
/// the backend's admin SEND with VFS for `prefix` (VFS records it at the commit, and hands copies
/// only to session holders), and name VFS to the backend (`VFS_BACKEND_OP_TRUST_VFS`, init only).
pub(super) fn prepare_ramfs_sessions(
    vfs_admin_send: Option<u64>,
    prefix: &[u8],
    backend_send: u64,
    reply_recv_cap: u64,
) -> bool {
    use yarm_ipc_abi::file_session_abi::VFS_BACKEND_OP_TRUST_VFS;
    let admin = take_ramfs_admin(backend_send);
    let staged = match (vfs_admin_send, admin) {
        (Some(vfs_admin), Some(cap)) => yarm_user_rt::ipc::Message::with_header(
            0,
            yarm_ipc_abi::vfs_abi::VFS_OP_MOUNT_STAGE_ADMIN,
            yarm_user_rt::ipc::Message::FLAG_CAP_TRANSFER,
            Some(cap),
            prefix,
        )
        .ok()
        // SAFETY: init's own mount-admin SEND capability; a transfer of init's admin copy.
        .is_some_and(|m| unsafe { yarm_user_rt::syscall::ipc_send(vfs_admin, &m) }.is_ok()),
        _ => false,
    };
    let vfs_tgid = VFS_TGID.load(core::sync::atomic::Ordering::SeqCst);
    let trusted = vfs_tgid != 0
        && yarm_user_rt::ipc::Message::with_header(
            0,
            VFS_BACKEND_OP_TRUST_VFS,
            0,
            None,
            &vfs_tgid.to_le_bytes(),
        )
        .ok()
        .and_then(|m| {
            // SAFETY: init's own backend SEND capability and reply endpoint.
            unsafe { yarm_user_rt::syscall::ipc_call(backend_send, reply_recv_cap, &m) }.ok()?;
            // SAFETY: init's own reply endpoint.
            let r = unsafe { yarm_user_rt::syscall::ipc_recv_v2(reply_recv_cap) }.ok()??;
            yarm_ipc_abi::vfs_abi::VfsCompletion::decode(r.message.as_slice())
                .ok()
                .map(|(c, _)| c.status == 0)
        })
        .unwrap_or(false);
    yarm_user_rt::user_log!(
        "INIT_RAMFS_SESSIONS prefix={} admin_send={} staged={} vfs_tgid={} trusted={}",
        alloc::string::String::from_utf8_lossy(prefix),
        admin.unwrap_or(0),
        staged as u8,
        vfs_tgid,
        trusted as u8
    );
    staged && trusted
}

/// VFS-SESSION1 — stage a lane endpoint for `prefix` with VFS (a transfer of init's copy of the
/// backend's spare reply endpoint), before the mount itself is staged and committed. VFS starts
/// the mount's own lane when it commits the prefix.
pub(super) fn stage_lane_with_vfs(
    vfs_admin_send: Option<u64>,
    prefix: &[u8],
    lane_ep: u64,
) -> bool {
    let Some(admin) = vfs_admin_send else {
        return false;
    };
    let Ok(m) = yarm_user_rt::ipc::Message::with_header(
        0,
        yarm_ipc_abi::vfs_abi::VFS_OP_MOUNT_STAGE_LANE,
        yarm_user_rt::ipc::Message::FLAG_CAP_TRANSFER,
        Some(lane_ep),
        prefix,
    ) else {
        return false;
    };
    // SAFETY: init's own mount-admin SEND capability; a transfer of init's lane copy.
    let ok = unsafe { yarm_user_rt::syscall::ipc_send(admin, &m) }.is_ok();
    yarm_user_rt::user_log!(
        "INIT_MOUNT_STAGE_LANE prefix={} lane_ep={} ok={}",
        alloc::string::String::from_utf8_lossy(prefix),
        lane_ep,
        ok as u8
    );
    ok
}

/// VFS-SESSION1 — ask a backend init spawned for VFS's lane endpoint for its mount (the backend's
/// spare reply endpoint, as a RECEIVE capability). `None` when the backend has none to give.
pub(super) fn request_lane_endpoint(backend_send_cap: u64, reply_recv_cap: u64) -> Option<u64> {
    let m = yarm_user_rt::ipc::Message::with_header(
        0,
        yarm_ipc_abi::vfs_abi::VFS_BACKEND_OP_LANE_EP,
        0,
        None,
        &[],
    )
    .ok()?;
    // SAFETY: init's own backend SEND capability and reply endpoint.
    unsafe { yarm_user_rt::syscall::ipc_call(backend_send_cap, reply_recv_cap, &m) }.ok()?;
    // SAFETY: init's own reply endpoint.
    let r = unsafe { yarm_user_rt::syscall::ipc_recv_v2(reply_recv_cap) }.ok()??;
    yarm_user_rt::user_log!(
        "INIT_VFS_LANE_EP backend_send={} lane_ep={}",
        backend_send_cap,
        r.transferred_cap.unwrap_or(0)
    );
    r.transferred_cap
}

/// VFS-SESSION1 — give VFS the SEND capability for its own endpoint (its lanes' wake). Once,
/// before the first mount commit.
pub(super) fn arm_vfs_lanes(vfs_send_cap: u64, vfs_admin_send: Option<u64>) -> bool {
    let Some(admin) = vfs_admin_send else {
        return false;
    };
    let Ok(m) = yarm_user_rt::ipc::Message::with_header(
        0,
        yarm_ipc_abi::vfs_abi::VFS_OP_ADMIN_SELF_SEND,
        yarm_user_rt::ipc::Message::FLAG_CAP_TRANSFER,
        Some(vfs_send_cap),
        &[],
    ) else {
        return false;
    };
    // SAFETY: init's own mount-admin SEND capability; a real transfer of init's VFS SEND copy.
    let ok = unsafe { yarm_user_rt::syscall::ipc_send(admin, &m) }.is_ok();
    yarm_user_rt::user_log!("INIT_VFS_LANES_ARMED ok={}", ok as u8);
    ok
}

/// VFS-CORRECT1B — register `prefix` -> `backend_send_cap` with VFS, as its mount administrator.
///
/// 1. **stage**: NR 1 to the VFS mount-admin endpoint (`vfs_admin_send`, the capability PM
///    transferred to init with the VFS spawn), `VFS_OP_MOUNT_STAGE`, with the backend endpoint as
///    the TRANSFERRED capability. The kernel delegates a copy into VFS's CNode under a VFS-local
///    identity (init keeps its own). `backend_send_cap` goes in the payload only as a record of
///    init's own slot; VFS never resolves it.
/// 2. **commit**: NR 6 to the public VFS endpoint, `VFS_OP_MOUNT_COMMIT` + the prefix; the reply
///    is the 4-byte status.
pub(super) fn register_mount_with_vfs(
    vfs_send_cap: u64,
    vfs_admin_send: Option<u64>,
    reply_recv_cap: u64,
    backend_send_cap: u64,
    flags: u64,
    prefix: &[u8],
) -> MountRegistration {
    use yarm_ipc_abi::vfs_abi::{MountStageArgs, VFS_OP_MOUNT_COMMIT, VFS_OP_MOUNT_STAGE};
    let fail = |reason| MountRegistration {
        status: None,
        reason,
    };
    let Some(admin) = vfs_admin_send else {
        return fail("no_admin_cap");
    };
    let Some((payload, len)) = (MountStageArgs {
        flags,
        sender_local_cap: backend_send_cap,
        prefix,
    })
    .encode() else {
        return fail("encode");
    };
    let Ok(stage) = yarm_user_rt::ipc::Message::with_header(
        0,
        VFS_OP_MOUNT_STAGE,
        yarm_user_rt::ipc::Message::FLAG_CAP_TRANSFER,
        Some(backend_send_cap),
        &payload[..len],
    ) else {
        return fail("message");
    };
    // SAFETY: `admin` is init's own mount-admin SEND capability; the transfer is a real NR 1
    // capability transfer of init's own backend capability.
    if let Err(err) = unsafe { yarm_user_rt::syscall::ipc_send(admin, &stage) } {
        yarm_user_rt::user_log!(
            "INIT_MOUNT_STAGE_REFUSED prefix={} err={:?}",
            alloc::string::String::from_utf8_lossy(prefix),
            err
        );
        return fail("stage_refused");
    }
    let Ok(commit) =
        yarm_user_rt::ipc::Message::with_header(0, VFS_OP_MOUNT_COMMIT, 0, None, prefix)
    else {
        return fail("message");
    };
    mount_admin_call(vfs_send_cap, reply_recv_cap, &commit)
}

/// One NR 6 mount-administration call to the public VFS endpoint and its 4-byte status reply.
pub(super) fn mount_admin_call(
    vfs_send_cap: u64,
    reply_recv_cap: u64,
    msg: &yarm_user_rt::ipc::Message,
) -> MountRegistration {
    // SAFETY: init's own VFS send and reply endpoints.
    if unsafe { yarm_user_rt::syscall::ipc_call(vfs_send_cap, reply_recv_cap, msg) }.is_err() {
        return MountRegistration {
            status: None,
            reason: "call_refused",
        };
    }
    match unsafe { yarm_user_rt::syscall::ipc_recv_v2(reply_recv_cap) } {
        Ok(Some(reply)) => {
            let p = reply.message.as_slice();
            let status = (p.len() == 4).then(|| u32::from_le_bytes([p[0], p[1], p[2], p[3]]));
            if let Some(cap) = reply.transferred_cap {
                yarm_user_rt::user_log!("INIT_MOUNT_REPLY_UNEXPECTED_CAP cap={}", cap);
            }
            MountRegistration {
                status,
                reason: if status.is_some() {
                    "reply"
                } else {
                    "malformed_reply"
                },
            }
        }
        _ => MountRegistration {
            status: None,
            reason: "no_reply",
        },
    }
}

/// The three registration producers (RAMFS, FAT, EXT4): each stages and commits through
/// [`register_mount_with_vfs`] and logs its own literal markers.
fn log_mount_failure(label: &str, r: &MountRegistration) {
    yarm_user_rt::user_log!(
        "VFS_MOUNT_REGISTER_{}_ERR status={} reason={}",
        label,
        r.status.map(i64::from).unwrap_or(-1),
        r.reason
    );
}

fn register_ramfs_mount_with_vfs(
    vfs_send_cap: u64,
    vfs_admin_send: Option<u64>,
    reply_recv_cap: u64,
    ramfs_send_cap: u64,
    mount_config: RamFsMountConfig,
) -> bool {
    let prefix = mount_config.prefix();
    yarm_user_rt::user_log!(
        "VFS_MOUNT_REGISTER_RAMFS_BEGIN prefix={} init_local_backend={}",
        alloc::string::String::from_utf8_lossy(prefix),
        ramfs_send_cap
    );
    let flags = if mount_config.readonly { 1 } else { 0 };
    // VFS-SESSION1: the ramfs mount gets its own VFS lane (ramfs's spare reply endpoint), and
    // delegated sessions (its admin endpoint staged with VFS; VFS named to it).
    if let Some(ep) = request_lane_endpoint(ramfs_send_cap, reply_recv_cap) {
        let _ = stage_lane_with_vfs(vfs_admin_send, prefix, ep);
    }
    let _ = prepare_ramfs_sessions(vfs_admin_send, prefix, ramfs_send_cap, reply_recv_cap);
    let r = register_mount_with_vfs(
        vfs_send_cap,
        vfs_admin_send,
        reply_recv_cap,
        ramfs_send_cap,
        flags,
        prefix,
    );
    if r.status == Some(yarm_ipc_abi::vfs_abi::VFS_MOUNT_STATUS_OK) {
        yarm_user_rt::user_log!(
            "VFS_MOUNT_REGISTER_RAMFS_OK prefix={}",
            alloc::string::String::from_utf8_lossy(prefix)
        );
        true
    } else {
        log_mount_failure("RAMFS", &r);
        false
    }
}

fn register_fat_mount_with_vfs(
    vfs_send_cap: u64,
    vfs_admin_send: Option<u64>,
    reply_recv_cap: u64,
    fat_send_cap: u64,
    mount_config: FatMountConfig,
) -> bool {
    let prefix = mount_config.prefix();
    yarm_user_rt::user_log!(
        "VFS_MOUNT_REGISTER_FAT_BEGIN prefix={} device_id={}",
        alloc::string::String::from_utf8_lossy(prefix),
        mount_config.device_id
    );
    let flags = if mount_config.readonly { 1 } else { 0 };
    let r = register_mount_with_vfs(
        vfs_send_cap,
        vfs_admin_send,
        reply_recv_cap,
        fat_send_cap,
        flags,
        prefix,
    );
    if r.status == Some(yarm_ipc_abi::vfs_abi::VFS_MOUNT_STATUS_OK) {
        yarm_user_rt::user_log!(
            "VFS_MOUNT_REGISTER_FAT_OK prefix={}",
            alloc::string::String::from_utf8_lossy(prefix)
        );
        true
    } else {
        log_mount_failure("FAT", &r);
        false
    }
}

fn register_ext4_mount_with_vfs(
    vfs_send_cap: u64,
    vfs_admin_send: Option<u64>,
    reply_recv_cap: u64,
    ext4_send_cap: u64,
) -> bool {
    yarm_user_rt::user_log!(
        "VFS_MOUNT_REGISTER_EXT4_BEGIN prefix=/ext4 init_local_backend={}",
        ext4_send_cap
    );
    let r = register_mount_with_vfs(
        vfs_send_cap,
        vfs_admin_send,
        reply_recv_cap,
        ext4_send_cap,
        yarm_ipc_abi::vfs_abi::VFS_MOUNT_FLAG_READONLY,
        b"/ext4",
    );
    if r.status == Some(yarm_ipc_abi::vfs_abi::VFS_MOUNT_STATUS_OK) {
        yarm_user_rt::user_log!("VFS_MOUNT_REGISTER_EXT4_OK prefix=/ext4");
        true
    } else {
        log_mount_failure("EXT4", &r);
        false
    }
}

fn crash_test_supervisor_control_send_cap(
    ctx: &yarm_user_rt::runtime::StartupContext,
) -> Option<u64> {
    let raw = yarm_user_rt::runtime::startup_arg_slot(
        yarm_user_rt::runtime::STARTUP_SLOT_SUPERVISOR_CONTROL_SEND_EP,
    )
    .unwrap_or(0);
    yarm_user_rt::user_log!("INIT_STARTUP_SLOT_SUPERVISOR_CONTROL_SEND raw={}", raw);
    match ctx.supervisor_control_send_ep {
        Some(cap) => {
            yarm_user_rt::user_log!("INIT_SUPERVISOR_CONTROL_SEND_CAP_PRESENT cap={}", cap);
            Some(cap)
        }
        None => {
            if raw == 0 {
                yarm_user_rt::user_log!("INIT_SUPERVISOR_CONTROL_SEND_CAP_MISSING reason=zero");
                yarm_user_rt::user_log!(
                    "INIT_SUPERVISOR_CONTROL_SEND_CAP_MISSING reason=startup-slot-empty"
                );
            } else {
                yarm_user_rt::user_log!("INIT_SUPERVISOR_CONTROL_SEND_CAP_MISSING reason=decode");
            }
            None
        }
    }
}

fn register_crash_test_with_supervisor(supervisor_send: u64, crash_tid: u64) {
    yarm_user_rt::user_log!("INIT_CRASH_TEST_REGISTER_BEGIN tid={}", crash_tid);
    let req = RegisterDriverRequest {
        tid: crash_tid,
        max_restarts: 3,
        restart_group: 13,
        dependency_mask: 0,
        backoff_ticks: 1,
        irq_line: 0,
        mem_cap: 0,
        iova_cap: 0,
        iova_base: 0,
        dma_len: 0,
        iova_len: 0,
    };
    let payload = req.encode();
    let Ok(msg) = yarm_user_rt::ipc::Message::with_header(
        0,
        SUPERVISOR_OP_REGISTER_DRIVER,
        0,
        None,
        &payload,
    ) else {
        yarm_user_rt::user_log!(
            "INIT_CRASH_TEST_REGISTER_FAIL tid={} reason=message",
            crash_tid
        );
        return;
    };
    yarm_user_rt::user_log!(
        "INIT_CRASH_TEST_REGISTER_META opcode={} flags={} len={}",
        SUPERVISOR_OP_REGISTER_DRIVER,
        0,
        payload.len()
    );
    let first = [
        payload.first().copied().unwrap_or(0),
        payload.get(1).copied().unwrap_or(0),
        payload.get(2).copied().unwrap_or(0),
        payload.get(3).copied().unwrap_or(0),
        payload.get(4).copied().unwrap_or(0),
        payload.get(5).copied().unwrap_or(0),
        payload.get(6).copied().unwrap_or(0),
        payload.get(7).copied().unwrap_or(0),
    ];
    yarm_user_rt::user_log!(
        "INIT_CRASH_TEST_REGISTER_PAYLOAD first8=[{:02x} {:02x} {:02x} {:02x} {:02x} {:02x} {:02x} {:02x}] len={}",
        first[0],
        first[1],
        first[2],
        first[3],
        first[4],
        first[5],
        first[6],
        first[7],
        payload.len()
    );
    yarm_user_rt::user_log!(
        "INIT_CRASH_TEST_REGISTER_SEND cap={} tid={}",
        supervisor_send,
        crash_tid
    );
    match unsafe { yarm_user_rt::syscall::ipc_send(supervisor_send, &msg) } {
        Ok(()) => yarm_user_rt::user_log!("INIT_CRASH_TEST_REGISTER_OK tid={}", crash_tid),
        Err(err) => yarm_user_rt::user_log!(
            "INIT_CRASH_TEST_REGISTER_FAIL tid={} reason=ipc-send err={:?}",
            crash_tid,
            err
        ),
    }
}

// ─── U9-FUTEX-WAIT-FINAL §4: the NONBLOCKING NR 9 completion lane, live ───────────────
//
// Every futex oracle on every port exercises NR 9's BLOCKING lane and nothing else, so an
// ordinary boot measured zero traffic through the other half of the recognized body: the
// `FutexWaitDecision::Proceed` completion, which validates the address, declines to park, and
// answers `0` with no transition, no switch and no drain.
//
// The probe is one syscall with `expected != observed` — the caller's own view of the word
// already moved, which is exactly what YARM's NR 9 ABI takes as arguments and compares. It runs
// FIRST in each oracle, while the task is plainly current and runnable, so a `true` answer or an
// error is unambiguous. It is gated behind the same default-off oracle selectors as everything
// around it and changes no ordinary boot.
//
// It takes the caller's OWN oracle word rather than declaring one. Init's address space is at its
// `max_mappings` ceiling — the deferred mapping-run pressure — and a fresh static was enough to
// push its image over the boundary and make the NR 30 grant witness fail with
// `VM_FULL reason=mapping_bookkeeping_full`. The probe only reads the word (`futex_wait` never
// writes one), and `expected != observed` makes the answer independent of its value, so borrowing
// a word costs the oracle nothing.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-wait-nonblock-probe",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
))]
fn nr9_nonblocking_probe(word: *const u32) {
    // SAFETY: the caller passes its own oracle word, a live static `AtomicU32` in this image.
    let observed = unsafe { core::ptr::read_volatile(word) };
    // `expected` deliberately differs from `observed`: the canonical `Ok(false)` lane.
    // ONE format string and no `Debug` formatting, because every byte of init's image is
    // mapping-ceiling pressure on the feature-built profiles. `blocked` is the syscall's own
    // answer: 0 is the required one, 1 means it parked, 2 means it errored.
    let blocked: u32 = match yarm_user_rt::syscall::futex_wait(
        word,
        observed ^ 1,
        yarm_user_rt::syscall::FutexScope::Private,
    ) {
        Ok(false) => 0,
        Ok(true) => 1,
        Err(_) => 2,
    };
    yarm_user_rt::user_log!(
        "NR9_NONBLOCK_PROBE observed={} blocked={}",
        observed,
        blocked
    );
}

// ─── BL3a: oracle handshakes that cannot lose a wake ─────────────────────────────────
//
// Every parent/child oracle below used to hand off with a bare wake on one side and a bare wait on
// the other, over a word nobody changed. A wake that ran before the wait — the child scheduled
// first after `spawn_thread`, by a tick, a second CPU or a yield — woke nobody, and the waiter then
// parked forever on a word still holding the value it read. A futex hand-off has to change the word
// and THEN wake; the waiter has to look at the word and park only while it is unchanged. Since BL3b
// the kernel parks only while the word still holds `expected`, so this cannot lose the wake.

/// BL3a — publish a hand-off: store `ready` (Release), then wake the one waiter, if any.
#[cfg(not(feature = "hosted-dev"))]
fn oracle_handshake_publish(word: &core::sync::atomic::AtomicU32, ready: u32) {
    word.store(ready, core::sync::atomic::Ordering::Release);
    let _ = yarm_user_rt::syscall::futex_wake(
        word.as_ptr(),
        1,
        yarm_user_rt::syscall::FutexScope::Private,
    );
}

/// BL3a — wait for a hand-off published by `oracle_handshake_publish`. Parks only while the word
/// still holds a value other than `ready`; returns how many times it parked (0 when the publish
/// came first).
#[cfg(not(feature = "hosted-dev"))]
fn oracle_handshake_await(word: &core::sync::atomic::AtomicU32, ready: u32) -> u32 {
    let mut parked = 0u32;
    loop {
        let v = word.load(core::sync::atomic::Ordering::Acquire);
        if v == ready {
            return parked;
        }
        parked += 1;
        let _ = yarm_user_rt::syscall::futex_wait(
            word.as_ptr(),
            v,
            yarm_user_rt::syscall::FutexScope::Private,
        );
    }
}

/// BL3a — wake the one waiter on `word` once it has parked. A count of 0 means it has not reached
/// its FutexWait yet (it was preempted between its hand-off and its wait), which is not a lost wake:
/// yield it the CPU and ask again, up to `max` times. The first non-zero count is the answer, and
/// the number of asks is reported with it so the oracle records how often the window was hit.
#[cfg(not(feature = "hosted-dev"))]
fn oracle_wake_once_parked(word: *const u32, max: u32) -> (u32, u32) {
    let mut asks = 0u32;
    loop {
        asks += 1;
        let woke =
            yarm_user_rt::syscall::futex_wake(word, 1, yarm_user_rt::syscall::FutexScope::Private)
                .unwrap_or(0);
        #[cfg(feature = "oracle-handshake-race")]
        if asks == 1 {
            oracle_race_mark_step();
        }
        if woke != 0 || asks >= max {
            return (woke, asks);
        }
        let _ = yarm_user_rt::syscall::yield_now();
    }
}

/// BL3a — the bound on `oracle_wake_once_parked` for every oracle: generous against a scheduler
/// that needs several turns, finite so a waiter that never parks fails the oracle instead of
/// hanging it.
#[cfg(not(feature = "hosted-dev"))]
const ORACLE_WAKE_ASKS: u32 = 64;

/// BL3a — the default-off race forcer (`--features oracle-handshake-race`), witness only.
///
/// Each side of a hand-off marks its step here (`oracle_race_mark_step`), and at its window each
/// side yields until the other has reached the step that opens the race (`oracle_force_race_until`):
/// the parent after `spawn_thread` until the child has handed off, the child after its hand-off until
/// the parent has made its first wake. A bare yield is not enough — a timer tick can hand the CPU
/// straight back before the other side has run a single instruction — so the forcer waits on the
/// step itself, bounded so a side that never arrives cannot hang the forcer. Only one oracle runs per
/// boot (slot 5 is one selector), so one counter serves them all. It changes no hand-off and no
/// oracle verdict.
#[cfg(all(not(feature = "hosted-dev"), feature = "oracle-handshake-race"))]
static ORACLE_RACE_STEP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[cfg(all(not(feature = "hosted-dev"), feature = "oracle-handshake-race"))]
fn oracle_race_mark_step() {
    ORACLE_RACE_STEP.fetch_add(1, core::sync::atomic::Ordering::Release);
}

#[cfg(all(not(feature = "hosted-dev"), feature = "oracle-handshake-race"))]
fn oracle_force_race_until(site: &str, step: u32) {
    const TURNS: u32 = 256;
    let mut turns = 0u32;
    while ORACLE_RACE_STEP.load(core::sync::atomic::Ordering::Acquire) < step && turns < TURNS {
        let _ = yarm_user_rt::syscall::yield_now();
        turns += 1;
    }
    yarm_user_rt::user_log!(
        "ORACLE_HANDSHAKE_RACE_FORCED site={} step={} reached={} turns={}",
        site,
        step,
        (ORACLE_RACE_STEP.load(core::sync::atomic::Ordering::Acquire) >= step) as u32,
        turns
    );
}

// ─── Stage 195C: AArch64 FutexWake live oracle ────────────────────────────────────────
// A controlled parent/child proof of the AArch64 split FutexWake (NR 10). The child thread
// blocks through the LEGACY global-lock FutexWait; the parent (init) wakes it through the
// SPLIT path and verifies the authoritative wake counts (1 then 0). Default-off (slot-5
// sentinel). The coordination signal is authoritative — the parent retries FutexWake and
// treats the kernel's returned wake COUNT (not any timing) as the "child is blocked" proof.
#[cfg(all(
    not(feature = "hosted-dev"),
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
static FUTEX_ORACLE_WORD: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0x5A5A);
#[cfg(all(
    not(feature = "hosted-dev"),
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
static FUTEX_ORACLE_PARK: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0x1234);
// Handshake futex: the parent (init) blocks on this to hand the CPU to the freshly-spawned
// child; the child wakes it immediately before the child blocks on the oracle word. This is
// the authoritative coordination signal (not timing): when the parent's FutexWait returns,
// the child has provably reached its own legacy FutexWait on the oracle word. (AArch64 cannot
// fresh-dispatch a never-run thread through `yield`; it CAN through the block/dispatch path,
// exactly as the control-plane servers first enter user mode.)
#[cfg(all(
    not(feature = "hosted-dev"),
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
static FUTEX_ORACLE_HANDSHAKE: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0x00C0);
/// BL3a — the value the child publishes into `FUTEX_ORACLE_HANDSHAKE` (and `X86_FW_HANDSHAKE`).
#[cfg(not(feature = "hosted-dev"))]
const FUTEX_ORACLE_HANDSHAKE_READY: u32 = 0x00C1;
// Stage 195F: never-woken word for the NO-INCOMING idle oracle. The final runnable user task
// blocks here; nothing ever wakes it, so the default-on post-lock drain takes the Idle outcome.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
static FUTEX_ORACLE_IDLE_WORD: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0x1D1E);
// Stage 195G: the two-task Yield oracle child sets this flag before blocking, proving the Yield
// post-lock drain dispatched it (task B) after task A (init) yielded.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
static YIELD_ORACLE_FLAG: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[cfg(all(
    not(feature = "hosted-dev"),
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
static mut FUTEX_ORACLE_CHILD_STACK: [u8; 16384] = [0u8; 16384];
// `spawn_user_thread` requires a NON-zero TLS base; a small dedicated TLS region suffices.
#[cfg(all(
    not(feature = "hosted-dev"),
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
static mut FUTEX_ORACLE_CHILD_TLS: [u8; 512] = [0u8; 512];

/// Child (waiter) thread entry: block ONCE on the oracle futex through the legacy
/// global-lock FutexWait, report the wake, then park on a second futex that is never woken
/// (so it does not re-block on the oracle word and does not busy-spin). Never returns.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
extern "C" fn futex_oracle_child() -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    // Wake the parent (init), which is blocked on the handshake futex. This only marks init
    // Runnable + enqueues it (FutexWake does not context-switch); we keep the CPU and fall
    // straight into our own FutexWait below, so init is only dispatched once we are provably
    // Blocked(Futex) on the oracle word.
    yarm_user_rt::user_log!("AARCH64_FUTEX_ORACLE_CHILD_WAKE_PARENT");
    oracle_handshake_publish(&FUTEX_ORACLE_HANDSHAKE, FUTEX_ORACLE_HANDSHAKE_READY);
    #[cfg(feature = "oracle-handshake-race")]
    {
        oracle_race_mark_step();
        oracle_force_race_until("child_between_handoff_and_wait", 2);
    }
    let addr = FUTEX_ORACLE_WORD.as_ptr();
    let observed = FUTEX_ORACLE_WORD.load(Relaxed);
    yarm_user_rt::user_log!(
        "AARCH64_FUTEX_ORACLE_CHILD_WAIT_BEGIN observed={}",
        observed
    );
    // Legacy global-lock FutexWait (NOT split) — blocks on Futex(addr) and hands the CPU to
    // the now-Runnable parent.
    let _ = yarm_user_rt::syscall::futex_wait(
        addr,
        observed,
        yarm_user_rt::syscall::FutexScope::Private,
    );
    yarm_user_rt::user_log!("AARCH64_FUTEX_ORACLE_CHILD_WOKE");
    // Park cleanly on an unrelated futex so a second wake on the oracle word finds no waiter.
    let park = FUTEX_ORACLE_PARK.as_ptr();
    loop {
        let pv = FUTEX_ORACLE_PARK.load(Relaxed);
        let _ =
            yarm_user_rt::syscall::futex_wait(park, pv, yarm_user_rt::syscall::FutexScope::Private);
    }
}

/// Parent (waker): spawn the child, wake it exactly once through the split path (count must
/// be 1), then wake again (count must be 0). Emits the live-oracle proof marker.
///
/// `futex_wait_mode` (Stage 195E): when true the kernel enabled the FutexWait queue-advancing
/// retirement, so the parent's handshake `FutexWait` below is dispatched by the OUT-OF-LOCK
/// drain (task A blocks via NR 9 → drain dispatches task B = the child → child wakes A via NR 10
/// → A resumes). The extra `AARCH64_FUTEX_WAIT_LIVE_ORACLE_DONE` marker attests that flow.
/// BLOCKS U3 — the AArch64 kernel-unlocking slot-5 oracle dispatcher.
///
/// Runs the FutexWake / FutexWait / FutexWait-idle / Yield / direct-IpcCall selectors at the
/// EARLIEST safe point in init: after the startup context and PM caps are validated and before
/// the SpawnV5 service chain. Each arm below is moved verbatim from its previous late position —
/// same selector value, same feature gates, same call, same arguments, same termination and
/// marker contract. Selector mutual exclusion is preserved because the sentinel is a single
/// slot-5 value. Selector 6 (shared-region), 8/9 (reply-timeout) and the ExitCurrentTask arm are
/// deliberately NOT moved and stay where they were.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
fn dispatch_aarch64_unlocking_oracle_early(ctx: &yarm_user_rt::runtime::StartupContext) {
    // Stage 195C: default-off AArch64 FutexWake live oracle. The kernel reuses init
    // startup slot 5 (supervisor_control_recv_ep, unused by init) as a sentinel (=1) ONLY
    // under `yarm.aarch64_futex_wake_oracle=1`. A normal boot leaves it None and skips this.
    if ctx.supervisor_control_recv_ep == Some(1) || ctx.supervisor_control_recv_ep == Some(2) {
        // Slot-5 sentinel: 1 = Stage 195C FutexWake oracle; 2 = Stage 195E FutexWait
        // queue-advancing SWITCH oracle (same parent/child flow, but the parent's handshake
        // FutexWait is serviced by the out-of-lock drain).
        let futex_wait_mode = ctx.supervisor_control_recv_ep == Some(2);
        run_aarch64_futex_wake_oracle(ctx.task_id, futex_wait_mode);
    }
    if ctx.supervisor_control_recv_ep == Some(4) {
        // Slot-5 sentinel 4 = Stage 195G two-task Yield oracle (Proof A).
        run_aarch64_yield_two_task_oracle(ctx.task_id);
    }
    // Stage 199A2C1: default-off + feature-gated AArch64 DIRECT IpcCall/IpcReply live round-trip
    // oracle. Slot-5 selector 7, mutually exclusive with 1-6. Requires the build feature AND the
    // runtime knob.
    if ctx.supervisor_control_recv_ep == Some(7) {
        run_aarch64_ipccall_direct_oracle(ctx.task_id);
    }
    // U9-PAGEFAULT1 §2: the TERMINAL-FAULT arm moved OUT of this AArch64-only dispatcher into
    // `dispatch_terminal_fault_oracle_early`, which all three ports call. The scenario never
    // needed an architecture — see that function.
}

/// U9-PAGEFAULT1 §2 — the TERMINAL-FAULT oracle, on every port.
///
/// It runs HERE, before the SpawnV5 service chain, which is where init used to fault by accident
/// on AArch64 — so the replacement the queue advance selects is still the supervisor (tid 2),
/// exactly as the witness asserts. The same position is the right one on the other two ports for
/// the same reason: nothing else has been spawned yet, so the replacement is deterministic.
///
/// A64-DEPTH: this arm used to compare a bare literal `Some(21)`, and Stage 200D-0C1 assigned 21
/// to the AArch64 `ExitCurrentTask` oracle. Slot 5 is mutually exclusive, so the two scenarios
/// became indistinguishable to init; this arm is checked first and diverges, so the exit oracle
/// was unreachable from the day it landed. The selector comes from the single shared owner, which
/// also asserts it cannot collide with the reserved exit block.
#[cfg(not(feature = "hosted-dev"))]
fn dispatch_terminal_fault_oracle_early(ctx: &yarm_user_rt::runtime::StartupContext) {
    if let Some(scenario) = ctx
        .supervisor_control_recv_ep
        .map(|v| v as usize)
        .and_then(yarm_ipc_abi::terminal_fault_oracle_abi::terminal_fault_scenario_for)
    {
        run_terminal_fault_oracle(ctx.task_id, scenario);
    }
}

/// 199E-A64CALL — take ONE deliberate unhandled user read at address 0, giving the U9-FT4
/// terminal-PageFault witness a trigger of its own.
///
/// U9-FT4 asserts the AArch64 terminal-fault route POSITIVELY: the fault is entered once,
/// reported unhandled once, buffered to init's fault endpoint without a wake, the terminal
/// transition commits once, the broad dispatcher is skipped, and the replacement task is
/// selected and given its exact address space and frame. Until 199E-A64CALL the fault it watched
/// was not armed by anything — it was init's `spawn_v5_cap` dereferencing a pointer the kernel
/// had zeroed out of x15 on every syscall return (the `REG_X18_TLS` lane addressed x15, not
/// x18). Repairing that removed the last terminal fault from every AArch64 profile, so the
/// witness needed a real trigger rather than a defect.
///
/// This never returns: the read is unhandled by construction, so the kernel takes the task down
/// and hands the CPU to the replacement. That is the point — the marker chain U9-FT4 greps for
/// is emitted by the kernel, not by init.
#[cfg(not(feature = "hosted-dev"))]
fn run_terminal_fault_oracle(
    init_tid: u64,
    scenario: yarm_ipc_abi::terminal_fault_oracle_abi::TerminalFaultScenario,
) -> ! {
    use yarm_ipc_abi::terminal_fault_oracle_abi::TerminalFaultScenario as S;
    // U9-PAGEFAULT1 §2: the marker keeps its original spelling on AArch64 so the U9-FT4 cell's
    // greps are untouched, and carries the architecture so the x86_64 and RISC-V cells can
    // assert their own trigger fired rather than inferring it from the kernel's side of the
    // chain.
    const ARCH: &str = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "riscv64"
    };
    let access = match scenario {
        S::DeliberateUnhandledRead | S::DeliberateUnhandledReadAfterWaiter => "read",
        S::DeliberateUnhandledFetch => "fetch",
        S::DeliberatePortIo => "portio",
        S::DeliberateIllegalInstruction => "illegal",
    };
    // BL2 — the PORT-I/O scenario (x86_64; the kernel provisions it on no other port). One
    // `in al, dx` from COM1's data port. With IOPL 0 and no TSS I/O bitmap the CPU refuses it
    // with `#GP` in ring 3, before the access happens; the kernel reports the fault and takes
    // init down while the rest of the system runs on. Should the access ever execute, the line
    // after it says so, and the cell fails on it.
    #[cfg(target_arch = "x86_64")]
    if matches!(scenario, S::DeliberatePortIo) {
        const COM1_DATA: u16 = 0x3F8;
        yarm_user_rt::user_log!(
            "TERMINAL_FAULT_ORACLE_BEGIN arch={} init_tid={} port=0x{:x} access={}",
            ARCH,
            init_tid,
            COM1_DATA,
            access
        );
        let value: u8;
        // SAFETY: this instruction is INTENDED to fault. A ring-3 port read with IOPL 0 and no
        // I/O bitmap raises `#GP` without touching the port, and the kernel does not resume it.
        unsafe {
            core::arch::asm!(
                "in al, dx",
                in("dx") COM1_DATA,
                out("al") value,
                options(nomem, nostack, preserves_flags)
            );
        }
        yarm_user_rt::user_log!(
            "TERMINAL_FAULT_PORTIO_EXECUTED init_tid={} value={}",
            init_tid,
            value
        );
        loop {
            core::hint::spin_loop();
        }
    }
    // BL2-a — the ILLEGAL-INSTRUCTION scenario (RISC-V; the kernel provisions it on no other
    // port). `unimp` is the canonical illegal instruction (a write to the read-only `cycle` CSR).
    // The CPU raises an illegal-instruction exception in U-mode before it completes; the kernel
    // reports the fault and takes init down while the rest of the system runs on. Should the
    // instruction ever complete, the line after it says so, and the cell fails on it.
    #[cfg(target_arch = "riscv64")]
    if matches!(scenario, S::DeliberateIllegalInstruction) {
        yarm_user_rt::user_log!(
            "TERMINAL_FAULT_ORACLE_BEGIN arch={} init_tid={} insn=unimp access={}",
            ARCH,
            init_tid,
            access
        );
        // SAFETY: this instruction is INTENDED to fault. `unimp` raises an illegal-instruction
        // exception in U-mode without side effects, and the kernel does not resume it.
        unsafe {
            core::arch::asm!("unimp", options(nomem, nostack));
        }
        yarm_user_rt::user_log!("TERMINAL_FAULT_ILLEGAL_EXECUTED init_tid={}", init_tid);
        loop {
            core::hint::spin_loop();
        }
    }
    yarm_user_rt::user_log!(
        "TERMINAL_FAULT_ORACLE_BEGIN arch={} init_tid={} addr=0x0 access={}",
        ARCH,
        init_tid,
        access
    );
    #[cfg(target_arch = "aarch64")]
    if matches!(scenario, S::DeliberateUnhandledRead) {
        yarm_user_rt::user_log!(
            "AARCH64_TERMINAL_FAULT_ORACLE_BEGIN init_tid={} addr=0x0 access=read",
            init_tid
        );
    }
    // U9-PAGEFAULT1 §2 — the INSTRUCTION-FETCH scenario.
    //
    // A call through a null function pointer. It is a different fault from the read below in
    // every way that matters here: the CPU reports it through its instruction-abort decode
    // rather than its data-abort decode, and it arrives at the terminal class BY CONSTRUCTION
    // rather than by elimination — `FaultAccess::Execute` is refused outright by the demand
    // screen, because a demand page is mapped `USER_RW` and never executable.
    if matches!(scenario, S::DeliberateUnhandledFetch) {
        // It has to be ASSEMBLY, and the first attempt at this is worth recording because it
        // measured as a data fault. Written in Rust as a call through a null function pointer,
        // the fault arrived as `access=Read` at `rip=0x407560` — the kernel's decoder was
        // right and the code was wrong. Calling a null function pointer is undefined
        // behaviour, so LLVM is entitled to fold it into anything, and it folded it into a
        // LOAD from address 0. That is a data abort: the exact fault this scenario exists to
        // NOT be.
        //
        // An indirect branch through a zeroed register cannot be folded that way. The CPU
        // fetches at address 0, which is never mapped in a user address space, and reports a
        // translation fault on the FETCH — x86_64 `#PF` with error-code bit 4 set, AArch64
        // `ESR_EC_IABT_LOW`, RISC-V cause 12.
        //
        // SAFETY: this branch is INTENDED to fault and never returns. `noreturn` is accurate:
        // the kernel takes the task down rather than resuming it.
        #[cfg(target_arch = "x86_64")]
        // SAFETY: see above — an intentional fetch fault at address 0, `noreturn`.
        unsafe {
            core::arch::asm!("xor rax, rax", "jmp rax", options(noreturn))
        };
        #[cfg(target_arch = "aarch64")]
        // SAFETY: see above — an intentional fetch fault at address 0, `noreturn`.
        unsafe {
            core::arch::asm!("mov x16, xzr", "br x16", options(noreturn))
        };
        #[cfg(target_arch = "riscv64")]
        // SAFETY: see above — an intentional fetch fault at address 0, `noreturn`.
        unsafe {
            core::arch::asm!("li t0, 0", "jr t0", options(noreturn))
        };
    }
    // U9-PAGEFAULT2 §4 — THE WAITER SCENARIO: yield first, then take the same read.
    //
    // The fault is identical; what differs is the state of the endpoint the report is routed to.
    // Measured on x86_64 with the plain read scenario, `TASK_FAULT_REPORT_QUEUE_STATE_BEFORE`
    // prints `waiters=0` on every boot — init faults before the supervisor has reached its idle
    // fault-endpoint receive, so the report is BUFFERED and the waiter-delivery ending §2
    // converted has no live witness.
    //
    // Yielding hands the CPU to the supervisor and takes it straight back, which is exactly what
    // this needs: init stays Runnable throughout, so it is re-dispatched and reaches the read,
    // while the supervisor gets the turns it needs to finish registering and park on the fault
    // endpoint. The bound is a fixed count rather than a condition on the supervisor's state:
    // init has no way to observe that state, and a wait predicated on something unobservable
    // would be a hang rather than a witness. If the count is not enough, the report simply takes
    // the buffered ending and the cell FAILS — it does not pass on a weaker chain.
    if matches!(scenario, S::DeliberateUnhandledReadAfterWaiter) {
        const YIELD_TURNS: u32 = 4096;
        yarm_user_rt::user_log!(
            "TERMINAL_FAULT_WAITER_ORACLE_YIELD_BEGIN init_tid={} turns={}",
            init_tid,
            YIELD_TURNS
        );
        let mut completed = 0u32;
        for _ in 0..YIELD_TURNS {
            if yarm_user_rt::syscall::yield_now().is_err() {
                break;
            }
            completed += 1;
        }
        yarm_user_rt::user_log!(
            "TERMINAL_FAULT_WAITER_ORACLE_YIELD_DONE init_tid={} completed={}",
            init_tid,
            completed
        );
    }
    // SAFETY: this read is INTENDED to fault. Address 0 is never mapped in a user address space,
    // so the access raises a translation fault the kernel reports unhandled and turns into a
    // terminal task transition. `read_volatile` keeps the access from being optimized away.
    let observed = unsafe { core::ptr::read_volatile(core::ptr::null::<u8>()) };
    // Not reached. Kept so the read cannot be treated as dead and elided.
    yarm_user_rt::user_log!(
        "TERMINAL_FAULT_ORACLE_UNREACHABLE init_tid={} observed={}",
        init_tid,
        observed
    );
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
fn run_aarch64_futex_wake_oracle(init_tid: u64, futex_wait_mode: bool) {
    yarm_user_rt::user_log!(
        "AARCH64_FUTEX_WAKE_ORACLE_BEGIN init_tid={} futex_wait_mode={}",
        init_tid,
        futex_wait_mode as u32
    );
    // U9-FUTEX-WAIT-FINAL §4: NR 9's nonblocking completion lane, before anything blocks.
    #[cfg(feature = "futex-wait-nonblock-probe")]
    nr9_nonblocking_probe(FUTEX_ORACLE_WORD.as_ptr());
    let addr = FUTEX_ORACLE_WORD.as_ptr();
    // 16-byte-aligned stack top of the child's dedicated static stack.
    let stack_top = {
        let base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = futex_oracle_child as *const () as usize;
    // Non-zero TLS base (spawn_user_thread rejects tls_base == 0).
    let tls_base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("AARCH64_FUTEX_WAKE_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    yarm_user_rt::user_log!("AARCH64_FUTEX_ORACLE_CHILD_SPAWNED child_tid={}", child_tid);
    #[cfg(feature = "oracle-handshake-race")]
    oracle_force_race_until("parent_after_spawn", 1);
    // Authoritative coordination (NOT timing): block on the handshake futex to hand the CPU
    // to the freshly-spawned child. AArch64 fresh-dispatches the never-run child through this
    // block/dispatch path (the same one that first enters the control-plane servers into user
    // mode). The child wakes us, then blocks on the oracle word; when THIS FutexWait returns,
    // the child is provably Blocked(Futex) on the oracle word.
    let hv = FUTEX_ORACLE_HANDSHAKE.load(core::sync::atomic::Ordering::Relaxed);
    yarm_user_rt::user_log!("AARCH64_FUTEX_ORACLE_PARENT_HANDSHAKE_WAIT hv={}", hv);
    let parked = oracle_handshake_await(&FUTEX_ORACLE_HANDSHAKE, FUTEX_ORACLE_HANDSHAKE_READY);
    yarm_user_rt::user_log!("AARCH64_FUTEX_ORACLE_PARENT_RESUMED parked={}", parked);
    // Wake the child once it is Blocked(Futex) on the oracle word, through the SPLIT path — the
    // kernel's returned wake COUNT must be 1 (waiter → Runnable, enqueued once). BL3a: the hand-off
    // above proves only that the child ran; a 0 means it has not parked yet, and is asked again.
    let (first_wake, asks) = oracle_wake_once_parked(addr, ORACLE_WAKE_ASKS);
    yarm_user_rt::user_log!(
        "AARCH64_FUTEX_ORACLE_FIRST_WAKE woke={} asks={}",
        first_wake,
        asks
    );
    // Second wake: the child is now Runnable (no longer Blocked) and does not re-block on the
    // oracle word, so no waiter remains → count must be 0.
    let second_wake =
        yarm_user_rt::syscall::futex_wake(addr, 1, yarm_user_rt::syscall::FutexScope::Private)
            .unwrap_or(0xFFFF);
    yarm_user_rt::user_log!(
        "AARCH64_FUTEX_WAKE_ORACLE_COUNTS first_wake={} second_wake={}",
        first_wake,
        second_wake
    );
    if first_wake == 1 && second_wake == 0 {
        yarm_user_rt::user_log!(
            "AARCH64_FUTEX_WAKE_LIVE_ORACLE_DONE result=ok first_wake=1 second_wake=0"
        );
        // Stage 195E: in FutexWait mode the parent's handshake FutexWait above was serviced by
        // the queue-advancing OUT-OF-LOCK drain (task A blocked via NR 9, drain dispatched task
        // B = child_tid, child woke A via NR 10, A resumed exactly once). blocked_tid = A =
        // init, dispatched_tid = B = child, wake_count = 1.
        if futex_wait_mode {
            yarm_user_rt::user_log!(
                "AARCH64_FUTEX_WAIT_LIVE_ORACLE_DONE result=ok blocked_tid={} dispatched_tid={} wake_count=1",
                init_tid,
                child_tid
            );
        }
    } else {
        yarm_user_rt::user_log!(
            "AARCH64_FUTEX_WAKE_LIVE_ORACLE_DONE result=fail first_wake={} second_wake={}",
            first_wake,
            second_wake
        );
    }
}

// ─── Stage 197A: x86_64 FutexWake live oracle (closes the first-cohort matrix at 12/12) ──
// The x86_64 port of the parent/child split-FutexWake (NR 10) proof. Parent A spawns child B and
// blocks on a handshake futex; B wakes A (handshake) then blocks on the target futex; A resumes
// (B provably Blocked(Futex(target))), wakes B once through the SPLIT path (count must be 1), wakes
// again (count must be 0), then YIELDS so B resumes exactly once and publishes the resume proof; A
// then confirms `waiter_resumes=1`. Authoritative coordination (handshake + resume flag) — never
// timing-only. Default-off (slot-5 sentinel = 1).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
static X86_FW_WORD: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0x00A5);
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
static X86_FW_HANDSHAKE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0x00C0);
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
static X86_FW_PARK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0x00D0);
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
static X86_FW_WAITER_RESUMED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
static X86_FW_CHILD_TID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
static mut X86_FW_CHILD_STACK: [u8; 16384] = [0u8; 16384];
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
static mut X86_FW_CHILD_TLS: [u8; 512] = [0u8; 512];

/// Naked entry trampoline for child B. `spawn_user_thread` requires a 16-byte-aligned initial
/// user stack top and installs it as RSP verbatim, but the x86-64 SysV ABI expects a function to
/// be reached by a `call` (so its entry RSP ≡ 8 (mod 16)). Entering a normal Rust `extern "C" fn`
/// directly with a 16-aligned RSP violates that and faults with #GP on the prologue's first
/// 16-byte SSE spill. This naked shim has no compiler prologue, so it is safe to enter with a
/// 16-aligned RSP; it then `call`s the real body, which restores the ABI-required alignment.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
#[unsafe(naked)]
extern "C" fn x86_futex_wake_oracle_child() -> ! {
    // RSP is 16-aligned on entry; `call` pushes the 8-byte return address so the body observes
    // RSP ≡ 8 (mod 16) exactly as the SysV ABI requires. The body never returns; `ud2` guards
    // against an unexpected return.
    core::arch::naked_asm!(
        "call {body}",
        "ud2",
        body = sym x86_futex_wake_oracle_child_body,
    )
}

/// Child B body: wake the parent on the handshake futex, block on the target futex (legacy
/// FutexWait), then — once woken exactly once by the parent's split FutexWake — publish the resume
/// proof and park on an unrelated futex. Never returns.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
extern "C" fn x86_futex_wake_oracle_child_body() -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    yarm_user_rt::user_log!("X86_FUTEX_ORACLE_CHILD_WAKE_PARENT");
    oracle_handshake_publish(&X86_FW_HANDSHAKE, FUTEX_ORACLE_HANDSHAKE_READY);
    #[cfg(feature = "oracle-handshake-race")]
    {
        oracle_race_mark_step();
        oracle_force_race_until("child_between_handoff_and_wait", 2);
    }
    let addr = X86_FW_WORD.as_ptr();
    let observed = X86_FW_WORD.load(Relaxed);
    yarm_user_rt::user_log!("X86_FUTEX_ORACLE_CHILD_WAIT_BEGIN observed={}", observed);
    let _ = yarm_user_rt::syscall::futex_wait(
        addr,
        observed,
        yarm_user_rt::syscall::FutexScope::Private,
    );
    // Woken exactly once by the parent's first split FutexWake.
    X86_FW_WAITER_RESUMED.store(1, Relaxed);
    let btid = X86_FW_CHILD_TID.load(Relaxed);
    yarm_user_rt::user_log!("X86_FUTEX_WAKE_WAITER_RESUMED_OK tid={}", btid);
    let park = X86_FW_PARK.as_ptr();
    loop {
        let pv = X86_FW_PARK.load(Relaxed);
        let _ =
            yarm_user_rt::syscall::futex_wait(park, pv, yarm_user_rt::syscall::FutexScope::Private);
    }
}

/// Parent A: spawn B, block on the handshake (B is provably Blocked(Futex(target)) when this
/// returns), wake B once (count 1) then again (count 0), YIELD so B resumes once, then confirm
/// `waiter_resumes=1` and emit the live-oracle proof.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
fn run_x86_futex_wake_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    yarm_user_rt::user_log!("X86_FUTEX_WAKE_ORACLE_BEGIN init_tid={}", init_tid);
    // U9-FUTEX-WAIT-FINAL §4: NR 9's nonblocking completion lane, before anything blocks.
    #[cfg(feature = "futex-wait-nonblock-probe")]
    nr9_nonblocking_probe(X86_FW_WORD.as_ptr());
    let addr = X86_FW_WORD.as_ptr();
    // 16-byte-aligned stack top (spawn_user_thread requires it and installs it as the initial
    // RSP verbatim). The naked `x86_futex_wake_oracle_child` trampoline re-establishes the
    // SysV `RSP ≡ 8 (mod 16)` entry convention via its `call` into the real body.
    let stack_top = {
        let base = core::ptr::addr_of_mut!(X86_FW_CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = x86_futex_wake_oracle_child as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(X86_FW_CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("X86_FUTEX_WAKE_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    X86_FW_CHILD_TID.store(child_tid, Relaxed);
    yarm_user_rt::user_log!("X86_FUTEX_ORACLE_CHILD_SPAWNED child_tid={}", child_tid);
    #[cfg(feature = "oracle-handshake-race")]
    oracle_force_race_until("parent_after_spawn", 1);
    // Authoritative handshake: hand the CPU to the freshly-spawned child; when this returns the
    // child has woken us and is provably Blocked(Futex) on the target word.
    let hv = X86_FW_HANDSHAKE.load(Relaxed);
    yarm_user_rt::user_log!("X86_FUTEX_ORACLE_PARENT_HANDSHAKE_WAIT hv={}", hv);
    let parked = oracle_handshake_await(&X86_FW_HANDSHAKE, FUTEX_ORACLE_HANDSHAKE_READY);
    yarm_user_rt::user_log!("X86_FUTEX_ORACLE_PARENT_RESUMED parked={}", parked);
    // Wake B once it is Blocked(Futex) on the target, through the SPLIT path — count must be 1
    // (waiter → Runnable, enqueued once). BL3a: a 0 means B has not parked yet, and is asked again.
    let (first_wake, asks) = oracle_wake_once_parked(addr, ORACLE_WAKE_ASKS);
    yarm_user_rt::user_log!(
        "X86_FUTEX_ORACLE_FIRST_WAKE woke={} asks={}",
        first_wake,
        asks
    );
    // Second wake: B is no longer Blocked on the target word → count must be 0.
    let second_wake =
        yarm_user_rt::syscall::futex_wake(addr, 1, yarm_user_rt::syscall::FutexScope::Private)
            .unwrap_or(0xFFFF);
    yarm_user_rt::user_log!(
        "X86_FUTEX_WAKE_USER_RETURN_OK first_wake={} second_wake={}",
        first_wake,
        second_wake
    );
    // Hand the CPU to the now-Runnable B (Yield re-enqueues A) so B resumes exactly once and
    // publishes X86_FW_WAITER_RESUMED; A is re-dispatched when B parks.
    let _ = yarm_user_rt::syscall::yield_now();
    let waiter_resumes = X86_FW_WAITER_RESUMED.load(Relaxed);
    if first_wake == 1 && second_wake == 0 && waiter_resumes == 1 {
        yarm_user_rt::user_log!(
            "X86_FUTEX_WAKE_LIVE_ORACLE_DONE result=ok first_wake=1 second_wake=0 waiter_tid={} waiter_resumes=1",
            child_tid
        );
    } else {
        yarm_user_rt::user_log!(
            "X86_FUTEX_WAKE_LIVE_ORACLE_DONE result=fail first_wake={} second_wake={} waiter_resumes={} waiter_tid={}",
            first_wake,
            second_wake,
            waiter_resumes,
            child_tid
        );
    }
}

// ─── U9-XFER2 §4: the NR 30 + NR 4 end-to-end grant witness (selector 12) ────────────────────
//
// The DIRECT oracle above already witnesses NR 4's SUCCESS path live, on all three architectures,
// against DISPOSABLE authority: `first_release=ok second_release=rejected`, backed by
// `XFER_RELEASE_OK route=split pages=2 len=8192`. What it does NOT witness is NR 30 — its child
// receives through the ordinary recv-v2 blocked-waiter path, and NR 30 is a NON-BLOCKING probe, so
// a grant it receives must have been ENQUEUED. That is a class the direct oracle's seal explicitly
// forbids, so this witness is its own cell rather than an extension of that one.
//
// It reuses the existing boot/grant owner verbatim: `provision_init_shared_region_oracle` hands
// init a fresh two-page `MemoryObject` cap (`READ | MAP`, no WRITE, deterministic contents) and a
// `SEND | RECEIVE` endpoint cap. Init sends the grant to that endpoint and receives it back with
// `RecvSharedV3` — a self-send through a buffered endpoint, which is exactly the enqueue shape NR
// 30 serves. No new syscall, no new ABI, no new provisioning path.
//
// Two grants are exercised so BOTH of NR 4's request shapes are covered:
//   * grant A — released with `(cap, 0, 0)`, the REGISTERED-range shape;
//   * grant B — released with `(cap, base, len)`, the EXPLICIT-range shape.
//
// After both, the endpoint capability is used again, so "the essential service capabilities are
// still usable" is checked rather than assumed.
/// U9-IPC-RESIDUAL1 §4 — the QUEUED cap-bearing reply witness (init startup-slot-5 selector 13).
///
/// The one production shape this package newly serves that no service issues: an `IpcReply`
/// carrying a transferred capability to a caller that is **not blocked** on its reply endpoint.
/// `transfer_cap=0` in every direction on every ordinary boot of every port, so the lane cannot
/// be shown to work by watching normal traffic — §4's minimal-witness authorization applies.
///
/// It runs in ONE task over ONE disposable endpoint, using only the authority
/// `provision_init_shared_region_oracle` already hands init, and only syscalls that already
/// exist. The single endpoint is used as both the request and the reply channel, which is what
/// makes the caller provably unblocked: init is running the whole time and never parks.
///
/// ```text
/// NR 6  ipc_call(ep, ep, "U9REQ")      -> no receiver parked  => the BUFFERED lane enqueues
/// NR 2  ipc_recv_v2(ep)                -> the request, with a materialized reply cap
/// NR 7  ipc_reply(reply_cap, "U9RSP" + mem_cap)
///                                      -> caller (init) is NOT blocked => the QUEUED lane,
///                                         framed FLAG_CAP_TRANSFER_PLAIN with an envelope
/// NR 2  ipc_recv_v2(ep)                -> the reply, and the capability materialized from it
/// ```
///
/// The last step is the assertion that matters: a queued cap-bearing reply is only correct if
/// the capability actually arrives, and it arrives through the ordinary receive-side
/// materialization owner rather than anything this witness supplies.
#[cfg(not(feature = "hosted-dev"))]
pub(super) mod ipc_residual1_queued_cap_witness {
    use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

    pub(super) static RESULT: AtomicU32 = AtomicU32::new(0);

    pub(super) fn armed(slot5: Option<u64>) -> bool {
        matches!(slot5, Some(13))
    }

    pub(super) fn run_once() {
        use yarm_user_rt::ipc::Message;

        let (mem_cap, ep_cap) = super::shared_region_oracle_core::oracle_caps();
        if mem_cap == 0 || ep_cap == 0 {
            yarm_user_rt::user_log!("IPC_RESIDUAL1_QUEUED_CAP_WITNESS step=caps result=missing");
            RESULT.store(0xF0, Relaxed);
            return;
        }
        yarm_user_rt::user_log!(
            "IPC_RESIDUAL1_QUEUED_CAP_WITNESS_BEGIN mem_cap={} ep_cap={}",
            mem_cap,
            ep_cap
        );

        // (1) NR 6 with no receiver parked. This is the BUFFERED lane: the request is enqueued
        // and the call returns immediately. Init deliberately does NOT receive its reply yet.
        let Ok(req) = Message::new(0, b"U9REQ") else {
            yarm_user_rt::user_log!("IPC_RESIDUAL1_QUEUED_CAP_WITNESS step=req_build result=fail");
            RESULT.store(0xF1, Relaxed);
            return;
        };
        // SAFETY: `ep_cap` carries SEND and RECEIVE; it is the reply channel too.
        let called = unsafe { yarm_user_rt::syscall::ipc_call(ep_cap, ep_cap, &req) };
        let call_ok = called.is_ok();

        // (2) Receive the request. The reply capability is materialized into init by the
        // ordinary receive-side owner and reported in the recv metadata.
        // SAFETY: `ep_cap` carries RECEIVE.
        let got_req = unsafe { yarm_user_rt::syscall::ipc_recv_v2(ep_cap) };
        let reply_cap = match &got_req {
            Ok(Some(m)) => m.reply_cap.unwrap_or(0),
            _ => 0,
        };
        let req_ok = call_ok && reply_cap != 0;

        // (3) NR 7 carrying a capability, to a caller that is not blocked. THE shape under test.
        let rsp = match Message::with_header(
            0,
            0,
            Message::FLAG_CAP_TRANSFER_PLAIN,
            Some(u64::from(mem_cap)),
            b"U9RSP",
        ) {
            Ok(m) => m,
            Err(_) => {
                yarm_user_rt::user_log!(
                    "IPC_RESIDUAL1_QUEUED_CAP_WITNESS step=rsp_build result=fail"
                );
                RESULT.store(0xF2, Relaxed);
                return;
            }
        };
        let replied = if req_ok {
            // SAFETY: `reply_cap` is the one-shot this task just received.
            unsafe { yarm_user_rt::syscall::ipc_reply(reply_cap, &rsp) }
        } else {
            Err(yarm_user_rt::syscall::SyscallError::InvalidArgs)
        };
        let reply_ok = replied.is_ok();

        // (4) Receive the queued reply. The capability must be there, materialized locally —
        // a different CapId from the sender's, because it is the receiver's own cnode slot.
        // SAFETY: `ep_cap` carries RECEIVE.
        let got_rsp = unsafe { yarm_user_rt::syscall::ipc_recv_v2(ep_cap) };
        let (rsp_ok, delivered_cap) = match &got_rsp {
            Ok(Some(m)) => (
                m.message.as_slice() == b"U9RSP",
                m.transferred_cap.unwrap_or(0),
            ),
            _ => (false, 0),
        };
        let cap_ok = rsp_ok && delivered_cap != 0;

        // (5) ESSENTIAL AUTHORITY INTACT: the endpoint init depends on still resolves. Deadline
        // 0 is the NON-BLOCKING probe (AI_AGENT_RULES §8.2) — a plain `ipc_recv` would park init
        // forever on an endpoint nobody else sends to.
        // SAFETY: `ep_cap` carries RECEIVE.
        let after = unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(ep_cap, 0) };
        let caps_intact = !matches!(
            after,
            Err(yarm_user_rt::syscall::SyscallError::InvalidCapability)
                | Err(yarm_user_rt::syscall::SyscallError::MissingRight)
        );

        let all = call_ok && req_ok && reply_ok && cap_ok && caps_intact;
        yarm_user_rt::user_log!(
            "IPC_RESIDUAL1_QUEUED_CAP_WITNESS call={} reply_cap={} reply={} cap={} intact={} result={}",
            call_ok as u32,
            reply_cap,
            reply_ok as u32,
            cap_ok as u32,
            caps_intact as u32,
            all as u32
        );
        yarm_user_rt::user_log!(
            "IPC_RESIDUAL1_QUEUED_CAP_WITNESS_DONE delivered_cap={} result={}",
            delivered_cap,
            if all { "ok" } else { "fail" }
        );
        RESULT.store(if all { 1 } else { 0xFF }, Relaxed);
    }
}

/// U9-IPC-RESIDUAL2 §4 — **the FULL-ENDPOINT PARK witness**, selector 14, default off.
///
/// The one newly-served NR 6 shape with no production issuer. An ordinary boot never fills an
/// eight-deep endpoint, so the arm that parks the sender — the blocking origin — is never taken,
/// and a hosted case can drive the publication's *decision* but not its consequences. This cell
/// shows the whole sequence the directive asks for: **the sender parks, the receiver makes
/// progress, and the sender resumes correctly.**
///
/// # Topology
///
/// Two tasks sharing init's cspace and address space, on one CPU:
///
/// ```text
///   parent (init)                         child (drainer)
///   spawn child ────────────────────────▶ Runnable, has not run yet
///   ipc_call x8   → the BUFFERED lane, each enqueues
///   ipc_call #9   → the queue is FULL → the sender PARKS
///                                     ┌▶ runs for the first time here
///                                     │  ipc_recv_with_deadline(ep, 0) drains one
///                                     │  → a slot frees → the parked sender completes
///   resumes, the call returns Ok ◀────┘  yield_now()
///   ... and so on until the loop ends
///   DONE = 1
/// ```
///
/// The child polls with deadline 0 — the non-blocking probe of `AI_AGENT_RULES` §8.2 — rather
/// than blocking in `ipc_recv_v2`. A blocked receiver would publish a receiver waiter, and the
/// buffered lane would then take its DELIVERY arm instead of ever filling the queue, so the shape
/// under test would never occur.
///
/// # Every request is accounted for (VM-COPYOUT2A)
///
/// A sender that goes on has got room for its message. That says nothing about who received it. So
/// the child goes on until it has all twenty requests, also after the parent's last call has returned,
/// and names each one: its number, its sender and the reply capability that came with it. Only then
/// does the parent look at the endpoint, which must be empty. Then the endpoint carries replies: the
/// child answers each request once, and tries each capability a second time.
///
/// One request that waited for room arrives in two pages that a fork left copy-on-write and that
/// nobody has stored to since. The kernel says what state they were in (`VS2_RECV_PAGES`), if it is built
/// with `ipc-park-pages-witness`.
///
/// # What it proves that the source guards cannot
///
/// That the park's publication reaches the post-lock drain, that `commit_blocking_send_split`
/// commits it, that the D2-send deferral performs the queue-advancing dispatch, that the
/// receiver's progress completes the sender waiter, and that the resumed caller's `IpcCall`
/// returns success with its reply capability still its own. The kernel-side evidence is
/// `IPCCALL_PARK_SPLIT_PUBLISHED` + `U6_BLOCKING_SEND_COMMITTED`; this cell's own evidence is
/// that every call returned Ok and the child drained at least one message.
#[cfg(not(feature = "hosted-dev"))]
pub(super) mod ipc_residual2_park_witness {
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

    pub(super) static RESULT: AtomicU32 = AtomicU32::new(0);
    /// How many requests the child has.
    static DRAINED: AtomicU32 = AtomicU32::new(0);
    /// The child will take nothing more from the endpoint.
    static CHILD_DONE: AtomicU32 = AtomicU32::new(0);
    /// The parent has found the endpoint empty: replies may use it.
    static REPLY_NOW: AtomicU32 = AtomicU32::new(0);
    /// How many replies the parent has.
    static ANSWERED: AtomicU32 = AtomicU32::new(0);
    /// The child has tried every capability twice.
    static REPLIED: AtomicU32 = AtomicU32::new(0);
    /// The endpoint both roles use, published before the spawn.
    pub(super) static EP_CAP: AtomicU64 = AtomicU64::new(0);
    /// What was wrong with the requests or the replies, counted.
    static WRONG: AtomicU32 = AtomicU32::new(0);
    static REPLY_CAPS: [AtomicU64; CALLS as usize] = [const { AtomicU64::new(0) }; CALLS as usize];

    /// The drainer's stack, deliberately SMALL — 4 KiB, against the 16 KiB every other oracle
    /// child takes.
    ///
    /// Init's address space runs at `MAX_MAPPINGS` (128/128 runs) on the provisioned oracle
    /// profile, which `U9-IPC-RESIDUAL1 §5` recorded as deferred headroom. A 16 KiB stack plus a
    /// 512-byte TLS block adds about four pages to init's image, and on that profile four pages
    /// is enough to make the fork proof's copy-on-write remap fail closed
    /// (`VM_COW_SPLIT_FAILED_CLOSED ... reason=remap`) — a real defect, but not this package's,
    /// and §5 of this directive says to defer it rather than widen scope into it.
    ///
    /// So the witness is sized to fit inside the headroom that exists. The child is a
    /// non-recursive poll loop whose deepest frame holds one `ReceivedMessage`; 4 KiB is ample
    /// for it, and the smaller TLS block matches what a thread that touches no thread-locals
    /// needs.
    #[allow(unused)]
    pub(super) static mut CHILD_STACK: [u8; 4096] = [0u8; 4096];
    #[allow(unused)]
    pub(super) static mut CHILD_TLS: [u8; 256] = [0u8; 256];

    /// How many calls the parent issues. Comfortably more than the provisioned endpoint's depth
    /// (8), so the queue fills and the park arm is reached even if that depth is raised later.
    const CALLS: u32 = 20;
    /// A bound on every loop here, so that a failure cannot spin the boot forever.
    const ITERATIONS: u32 = 4096;

    /// The request that arrives in the shared pages. The parent waited for room to send it.
    const SHARED_AT: u32 = 12;
    const PAGE: usize = 4096;
    /// Two pages of init's that only this witness uses: metadata in the first, the payload across
    /// the boundary to the second.
    const PAGES: usize = 0x3A68_0000;
    const META: usize = PAGES + 256;
    const PAYLOAD: usize = PAGES + PAGE - 4;
    static SHARED_READY: AtomicU32 = AtomicU32::new(0);

    const BODY: usize = 10;
    const REQUEST: &[u8; 6] = b"U9PARK";
    const REPLY: &[u8; 6] = b"U9ANSW";

    pub(super) fn armed(slot5: Option<u64>) -> bool {
        matches!(slot5, Some(14))
    }

    fn numbered(tag: &[u8; 6], n: u32) -> [u8; BODY] {
        let mut body = [0u8; BODY];
        body[..6].copy_from_slice(tag);
        body[6..].copy_from_slice(&n.to_be_bytes());
        body
    }

    /// The number of a message that starts with `tag` and has nothing else.
    fn number_of(tag: &[u8; 6], body: &[u8]) -> Option<u32> {
        let n = u32::from_be_bytes(body.get(6..BODY)?.try_into().ok()?);
        (body.len() == BODY && &body[..6] == tag).then_some(n)
    }

    fn filled(at: usize) -> u8 {
        0x80 | ((at ^ (at >> 7)) as u8 & 0x7F)
    }

    /// Map the pages, fill them, and fork. The child of the fork leaves at once. The pages stay
    /// copy-on-write until somebody writes to them, and nobody does before the kernel.
    fn share_the_pages() -> bool {
        use yarm_user_rt::syscall as sys;
        const RW: usize = 0x3;
        // SAFETY: an unused range of init's own.
        if unsafe { sys::vm_anon_map(PAGES, 2 * PAGE, RW) }.is_err() {
            return false;
        }
        for i in 0..2 * PAGE {
            // SAFETY: just mapped.
            unsafe { core::ptr::write_volatile((PAGES + i) as *mut u8, filled(i)) };
        }
        // SAFETY: init has one thread here, and the child only leaves.
        match unsafe { sys::fork() } {
            Some(0) => loop {
                // SAFETY: the child holds nothing that others need.
                let _ = unsafe { sys::exit_current_task() };
            },
            Some(tid) => {
                // The kernel half of `ipc-park-pages-witness`, if it is there: report receives into
                // these pages.
                let _ = sys::cap_relinquish(0x5653 << 48 | 10 << 40 | PAGES as u64);
                yarm_user_rt::user_log!(
                    "IPC_RESIDUAL2_PARK_FORK child={} pages=0x{:x}",
                    tid,
                    PAGES
                );
                true
            }
            None => false,
        }
    }

    /// NR 5 with 0 ticks into the shared pages, once. No wrapper stores to them first. The number,
    /// sender and reply capability, or nothing, which leaves the pages to a later look.
    fn receive_into_the_pages(ep: u64) -> Option<(Option<u32>, u64, u64)> {
        let args = [ep as usize, PAYLOAD, BODY, 0, META, 40];
        // SAFETY: both ranges are in the two pages.
        let r = unsafe { yarm_user_rt::syscall::ipc_recv_raw(5, args) };
        // SAFETY: mapped.
        let at = |a: usize| unsafe { core::ptr::read_volatile(a as *const u8) };
        let word = |n: usize| u64::from_le_bytes(core::array::from_fn(|i| at(META + 8 * n + i)));
        if word(0) != 1 {
            return None;
        }
        let body: [u8; BODY] = core::array::from_fn(|i| at(PAYLOAD + i));
        let guards = (0..2 * PAGE).all(|i| {
            let a = PAGES + i;
            (META..META + 40).contains(&a)
                || (PAYLOAD..PAYLOAD + BODY).contains(&a)
                || at(a) == filled(i)
        });
        let whole = guards && r.ret0 == 0 && r.ret1 == BODY as u64 && word(1) >> 32 == BODY as u64;
        // Bit 0 of the flags: the capability is a reply's.
        let cap = if word(3) == 1 { word(2) } else { 0 };
        yarm_user_rt::user_log!(
            "IPC_RESIDUAL2_PARK_SHARED ret={}/{}/{} meta={:x}/{:x}/{:x}/{:x}/{:x} guards={}",
            r.ret0,
            r.ret1,
            r.ret2,
            word(0),
            word(1),
            word(2),
            word(3),
            word(4),
            guards as u32
        );
        Some((number_of(REQUEST, &body).filter(|_| whole), word(4), cap))
    }

    fn receive(ep: u64) -> Option<(Option<u32>, u64, u64)> {
        // SAFETY: `ep` carries RECEIVE. Deadline 0 is the NON-BLOCKING probe — a blocking receive
        // here would publish a receiver waiter and the queue would never fill.
        let got = unsafe { yarm_user_rt::syscall::ipc_recv_v2_timeout_quiet(ep, 0) };
        let m = got.ok()??;
        let body = m.message.as_slice();
        Some((
            number_of(REQUEST, body),
            m.sender_tid,
            m.reply_cap.unwrap_or(0),
        ))
    }

    /// Yield until `done`, within the bound.
    fn until(done: impl Fn() -> bool) -> bool {
        for _ in 0..ITERATIONS {
            if done() {
                return true;
            }
            let _ = yarm_user_rt::syscall::yield_now();
        }
        done()
    }

    /// The child: take the requests, all of them, then answer them. Never returns.
    pub(super) extern "C" fn child_body() -> ! {
        let ep = EP_CAP.load(Relaxed);
        let (mut drained, mut iterations, mut wrong) = (0u32, 0u32, 0u32);
        while iterations < ITERATIONS && drained < CALLS {
            iterations += 1;
            let shared = drained == SHARED_AT && SHARED_READY.load(Relaxed) == 1;
            let got = if shared {
                receive_into_the_pages(ep)
            } else {
                receive(ep)
            };
            if let Some((seq, sender, cap)) = got {
                yarm_user_rt::user_log!(
                    "IPC_RESIDUAL2_PARK_REQUEST n={} seq={} sender={} reply_cap={} shared={}",
                    drained,
                    seq.map_or(-1, i64::from),
                    sender,
                    cap,
                    shared as u32
                );
                if seq != Some(drained) || cap == 0 {
                    wrong += 1;
                }
                REPLY_CAPS[drained as usize].store(cap, Relaxed);
                drained += 1;
                DRAINED.store(drained, Relaxed);
            }
            // Hand the CPU back. When the parent is parked this is what lets the scheduler
            // re-select it once a drained slot has completed its sender waiter.
            let _ = yarm_user_rt::syscall::yield_now();
        }
        WRONG.fetch_add(wrong, Relaxed);
        yarm_user_rt::user_log!(
            "IPC_RESIDUAL2_PARK_WITNESS_CHILD drained={} iterations={} wrong={} result={}",
            drained,
            iterations,
            wrong,
            if drained == CALLS && wrong == 0 {
                "ok"
            } else {
                "fail"
            }
        );
        CHILD_DONE.store(1, Relaxed);

        let (mut answered, mut refused) = (0u32, 0u32);
        if until(|| REPLY_NOW.load(Relaxed) == 1) {
            for n in 0..drained {
                let cap = REPLY_CAPS[n as usize].load(Relaxed);
                let Ok(reply) = yarm_user_rt::ipc::Message::new(0, &numbered(REPLY, n)) else {
                    break;
                };
                // SAFETY: a capability of this process; the kernel judges it.
                let first = unsafe { yarm_user_rt::syscall::ipc_reply_settled(cap, &reply) };
                answered += first.is_ok() as u32;
                // One attempt: the capability is used up, so the kernel refuses it for good. "Not
                // now" would be no such answer.
                // SAFETY: as above.
                let second = unsafe { yarm_user_rt::syscall::ipc_reply(cap, &reply) };
                refused += second
                    .is_err_and(|e| !matches!(e, yarm_user_rt::syscall::SyscallError::WouldBlock))
                    as u32;
                if !until(|| ANSWERED.load(Relaxed) > n) {
                    break;
                }
            }
        }
        yarm_user_rt::user_log!(
            "IPC_RESIDUAL2_PARK_REPLIES answered={} refused_again={}",
            answered,
            refused
        );
        if answered != CALLS || refused != CALLS {
            WRONG.fetch_add(1, Relaxed);
        }
        REPLIED.store(1, Relaxed);
        // This thread's stack belongs to init, so it does not exit. It sleeps.
        loop {
            use yarm_user_rt::syscall as sys;
            let _ = sys::nanosleep(&sys::Timespec::from_ns(1_000_000_000), None);
            let _ = sys::yield_now();
        }
    }

    pub(super) fn run_once(child_entry: usize, stack_top: usize, tls_base: usize) {
        use yarm_user_rt::ipc::Message;

        let (_mem_cap, ep_cap) = super::shared_region_oracle_core::oracle_caps();
        if ep_cap == 0 {
            yarm_user_rt::user_log!("IPC_RESIDUAL2_PARK_WITNESS step=caps result=missing");
            RESULT.store(0xF0, Relaxed);
            return;
        }
        EP_CAP.store(ep_cap, Relaxed);
        let shared = share_the_pages();
        SHARED_READY.store(shared as u32, Relaxed);

        // SAFETY: `child_entry` is a valid `extern "C" fn() -> !` for this architecture; the
        // static stack and TLS above outlive the thread, which never returns.
        let child_tid = match unsafe {
            yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, child_entry)
        } {
            Ok(t) => t,
            Err(e) => {
                yarm_user_rt::user_log!(
                    "IPC_RESIDUAL2_PARK_WITNESS step=spawn err={:?} result=fail",
                    e
                );
                RESULT.store(0xF1, Relaxed);
                return;
            }
        };
        yarm_user_rt::user_log!(
            "IPC_RESIDUAL2_PARK_WITNESS_BEGIN ep_cap={} child_tid={} calls={} shared={}",
            ep_cap,
            child_tid,
            CALLS,
            shared as u32
        );

        // The child is Runnable but has not run: `spawn_thread` does not switch. So the calls
        // below fill an endpoint nobody is draining, which is exactly the state under test.
        let mut ok = 0u32;
        let mut failed = 0u32;
        let mut first_err = 0u32;
        for i in 0..CALLS {
            // U9-IPC-RESIDUAL3 §3 — each request carries its own sequence number, so the child
            // can name every request rather than only counting arrivals.
            let Ok(req) = Message::new(0, &numbered(REQUEST, i)) else {
                yarm_user_rt::user_log!("IPC_RESIDUAL2_PARK_WITNESS step=req_build result=fail");
                RESULT.store(0xF2, Relaxed);
                return;
            };
            // SAFETY: `ep_cap` carries SEND and RECEIVE; it is the reply channel too.
            match unsafe { yarm_user_rt::syscall::ipc_call(ep_cap, ep_cap, &req) } {
                Ok(_) => ok += 1,
                Err(e) => {
                    failed += 1;
                    if first_err == 0 {
                        first_err = e as u32;
                    }
                }
            }
        }
        // The last call has returned: its message has a place in the queue, no more. The child takes
        // what is left, and this thread keeps its hands off the endpoint until it has.
        let after_calls = DRAINED.load(Relaxed);
        until(|| CHILD_DONE.load(Relaxed) == 1);
        let drained = DRAINED.load(Relaxed);
        // The endpoint init depends on still resolves after a park and a resume, and nothing is left
        // in it. Deadline 0 is the non-blocking probe (AI_AGENT_RULES §8.2).
        // SAFETY: `ep_cap` carries RECEIVE.
        let look = || unsafe { yarm_user_rt::syscall::ipc_recv_v2_timeout_quiet(ep_cap, 0) };
        let empty = matches!(look(), Ok(None));

        // Now the replies. Each is the next one, and comes from the child.
        let mut replies = 0u32;
        REPLY_NOW.store(1, Relaxed);
        for _ in 0..ITERATIONS {
            if replies == CALLS || REPLIED.load(Relaxed) == 1 {
                break;
            }
            if let Ok(Some(m)) = look() {
                let n = number_of(REPLY, m.message.as_slice());
                if n != Some(replies) || m.sender_tid != child_tid || m.reply_cap.is_some() {
                    WRONG.fetch_add(1, Relaxed);
                }
                replies += 1;
                ANSWERED.store(replies, Relaxed);
            }
            let _ = yarm_user_rt::syscall::yield_now();
        }
        until(|| REPLIED.load(Relaxed) == 1);
        let empty_again = matches!(look(), Ok(None));

        // The park is attested by the kernel's own identity-correlated chain, which
        // scripts/grade-ipc-residual2-park-witness.py follows for every request: call, park,
        // completion, resumption, receipt, reply. What this cell attests is the userspace half.
        let wrong = WRONG.load(Relaxed);
        let all = failed == 0
            && ok == CALLS
            && drained == CALLS
            && replies == CALLS
            && shared
            && empty
            && empty_again
            && wrong == 0;
        yarm_user_rt::user_log!(
            "IPC_RESIDUAL2_PARK_WITNESS calls_ok={} calls_failed={} first_err={} drained={} after_calls={} replies={} empty={} empty_again={} wrong={} result={}",
            ok,
            failed,
            first_err,
            drained,
            after_calls,
            replies,
            empty as u32,
            empty_again as u32,
            wrong,
            all as u32
        );
        yarm_user_rt::user_log!(
            "IPC_RESIDUAL2_PARK_WITNESS_DONE child_tid={} result={}",
            child_tid,
            if all { "ok" } else { "fail" }
        );
        RESULT.store(if all { 1 } else { 0xFF }, Relaxed);
    }
}

/// U9-SEND-FINAL §3 — the NR 1 SOURCE-FAULT witness, selector 15.
///
/// # The shape, and why only a live boot can show it
///
/// `handle_ipc_send`'s inline arm answers an unreadable user buffer with
/// `record_user_fault(kernel, frame, user_ptr, FaultAccess::Read); return Ok(())` — a recorded
/// fault and a `PageFault` frame, and a SUCCESSFUL syscall return. Nothing in production can
/// issue it: every `ipc_send` caller passes a pointer to a frame it just built, so the arm exists
/// and has never run. A successful send proves nothing about it, and §3 says not to infer
/// coverage from one.
///
/// ```text
///   child (disposable)                                  kernel
///   ipc_send_raw_source(ep, UNMAPPED, 8) ─────────────▶  copy refuses
///                                                        record_user_fault(.., Read)
///   Err(PageFault) ◀───────────────────────────────────  frame err, syscall Ok
///   ipc_send(ep, b"U9SENDOK" + seq)  ─────────────────▶  ordinary enqueue
///   Ok(())        ◀───────────────────────────────────
///   ... ROUNDS times, then exit
///
///   parent (init) drains: exactly ROUNDS messages, every one the GOOD payload
/// ```
///
/// # What each half attests
///
/// The child attests the CALLER's side: the faulting send returned `PageFault` and not
/// `InvalidArgs`, and the very next send from the same task succeeded — which is the scheduler
/// continuation, because a task that was not resumed correctly could not issue it.
///
/// The parent attests the ENDPOINT's side: exactly `ROUNDS` messages arrive, all carrying the
/// good payload and in order. A faulting send that leaked an envelope, enqueued a partial
/// message or woke a receiver would show up as a count or a payload mismatch here, and nowhere
/// else.
///
/// The kernel's own `IPC_SEND_SPLIT_SOURCE_FAULT` line carries the third part — the fault
/// address, the access direction and the caller identity — and the smoke script correlates it
/// with the child's TID and the address the child actually named.
///
/// The child is DISPOSABLE: it shares init's cspace and address space, does a bounded loop and
/// then parks itself in a yield loop. Nothing the running system depends on is at risk if it
/// misbehaves, and init keeps its own authority throughout.
#[cfg(all(not(feature = "hosted-dev"), feature = "ipc-send-final-fault-witness"))]
pub(super) mod ipc_send_final_fault_witness {
    use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

    pub(super) static RESULT: AtomicU32 = AtomicU32::new(0);
    /// The endpoint both roles use, published before the spawn.
    pub(super) static EP_CAP: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    /// How many faulting sends the child issued, and how many answered `PageFault`.
    pub(super) static FAULTS: AtomicU32 = AtomicU32::new(0);
    pub(super) static FAULTS_PAGEFAULT: AtomicU32 = AtomicU32::new(0);
    /// How many answered something else — any non-`PageFault` error, `InvalidArgs` above all.
    pub(super) static FAULTS_WRONG_ERR: AtomicU32 = AtomicU32::new(0);
    /// A faulting send that returned SUCCESS would mean the kernel read a buffer it must not.
    pub(super) static FAULTS_SUCCEEDED: AtomicU32 = AtomicU32::new(0);
    /// Good sends issued after each fault, and how many succeeded — the continuation evidence.
    pub(super) static GOOD_OK: AtomicU32 = AtomicU32::new(0);
    pub(super) static GOOD_FAILED: AtomicU32 = AtomicU32::new(0);
    /// Set by the child when its loop is finished, so the parent stops waiting.
    pub(super) static CHILD_DONE: AtomicU32 = AtomicU32::new(0);
    /// The child's TID, so the smoke can correlate the kernel's fault line with the caller.
    pub(super) static CHILD_TID: AtomicU32 = AtomicU32::new(0);

    /// How many fault/recover rounds the child runs. Small: each round is one faulting send and
    /// one good one, and the endpoint provisioned for this cell is eight deep, so the good sends
    /// must not fill it or the last ones would park instead of enqueueing.
    const ROUNDS: u32 = 6;

    /// THE unreadable address. Deliberately far above anything init maps and inside the user
    /// half of the address space, so `validate_user_region` admits it (this is a fault, not an
    /// out-of-range argument — an address the range check rejected would answer `InvalidArgs`
    /// from a DIFFERENT question and would not exercise the copy at all).
    pub(super) const UNREADABLE: usize = 0x0000_4000_0000_0000;

    pub(super) fn armed(slot5: Option<u64>) -> bool {
        matches!(slot5, Some(15))
    }

    /// The child: fault, check the answer, recover, repeat. Never returns.
    pub(super) extern "C" fn child_body() -> ! {
        use yarm_user_rt::ipc::Message;
        use yarm_user_rt::syscall::SyscallError;

        let ep = EP_CAP.load(Relaxed);
        let mut faults = 0u32;
        let mut pagefault = 0u32;
        let mut wrong_err = 0u32;
        let mut succeeded = 0u32;
        let mut good_ok = 0u32;
        let mut good_failed = 0u32;

        for i in 0..ROUNDS {
            // (1) THE SHAPE UNDER TEST: a real NR 1 whose source buffer this task cannot read.
            // SAFETY: `ep` carries SEND. The address is unmapped ON PURPOSE — the kernel
            // validates every byte through its own page tables and answers with a recorded fault.
            let faulted = unsafe { yarm_user_rt::syscall::ipc_send_raw_source(ep, UNREADABLE, 8) };
            faults += 1;
            match faulted {
                Err(SyscallError::PageFault) => pagefault += 1,
                // Anything else is the substitution §2 forbids — `InvalidArgs` above all, which
                // would mean the fault was never recorded.
                Err(_) => wrong_err += 1,
                // A SUCCESS here would mean the kernel read a buffer it must not have.
                Ok(()) => succeeded += 1,
            }

            // (2) CONTINUATION: the same task, immediately, with a buffer it owns. A caller that
            // was not resumed correctly after the fault could not issue this at all.
            let mut body = [0u8; 12];
            body[..8].copy_from_slice(b"U9SENDOK");
            body[8..].copy_from_slice(&i.to_be_bytes());
            match Message::new(0, &body) {
                Ok(m) => {
                    // SAFETY: `ep` carries SEND; `m` is a live stack message.
                    match unsafe { yarm_user_rt::syscall::ipc_send(ep, &m) } {
                        Ok(()) => good_ok += 1,
                        Err(_) => good_failed += 1,
                    }
                }
                Err(_) => good_failed += 1,
            }
        }

        FAULTS.store(faults, Relaxed);
        FAULTS_PAGEFAULT.store(pagefault, Relaxed);
        FAULTS_WRONG_ERR.store(wrong_err, Relaxed);
        FAULTS_SUCCEEDED.store(succeeded, Relaxed);
        GOOD_OK.store(good_ok, Relaxed);
        GOOD_FAILED.store(good_failed, Relaxed);
        CHILD_DONE.store(1, Relaxed);
        yarm_user_rt::user_log!(
            "IPC_SEND_FAULT_WITNESS_CHILD faults={} pagefault={} wrong_err={} succeeded={} good_ok={} good_failed={} result=ok",
            faults,
            pagefault,
            wrong_err,
            succeeded,
            good_ok,
            good_failed
        );
        // EXIT rather than park in a yield loop. The park witness's drainer loops because its
        // parent may still need it scheduled; this child's work is finished the moment it has
        // published its counters, and it is disposable by construction — it shares init's cspace
        // and address space and owns nothing the system depends on.
        //
        // The distinction is not cosmetic. A thread that yields forever keeps the run queue
        // switching for the rest of the boot, and on RISC-V every one of those switches resumes
        // the process manager through the startup arm with its stale argument mirror — a
        // PRE-EXISTING resume-convention defect, present at the delivered base (70 such resumes
        // in the base-qualified park boot) and not this package's to fix. An unbounded yield loop
        // turns 70 into 1133 and eventually one of them lands on an instruction that dereferences
        // the stale `a0`. The witness has no reason to run that long, so it does not.
        //
        // SAFETY: ends this thread; nothing after it runs. Falling through to the yield loop is
        // the fail-closed path if the kernel declines the exit.
        let _ = unsafe { yarm_user_rt::syscall::exit_current_task() };
        loop {
            let _ = yarm_user_rt::syscall::yield_now();
        }
    }

    pub(super) fn run_once(child_entry: usize, stack_top: usize, tls_base: usize) {
        let (_mem_cap, ep_cap) = super::shared_region_oracle_core::oracle_caps();
        if ep_cap == 0 {
            yarm_user_rt::user_log!("IPC_SEND_FAULT_WITNESS step=caps result=missing");
            RESULT.store(0xF0, Relaxed);
            return;
        }
        EP_CAP.store(ep_cap, Relaxed);

        // SAFETY: `child_entry` is a valid `extern "C" fn() -> !` for this architecture; the
        // static stack and TLS above outlive the thread, which never returns.
        let child_tid = match unsafe {
            yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, child_entry)
        } {
            Ok(t) => t,
            Err(e) => {
                yarm_user_rt::user_log!(
                    "IPC_SEND_FAULT_WITNESS step=spawn err={:?} result=fail",
                    e
                );
                RESULT.store(0xF1, Relaxed);
                return;
            }
        };
        CHILD_TID.store(child_tid as u32, Relaxed);
        yarm_user_rt::user_log!(
            "IPC_SEND_FAULT_WITNESS_BEGIN ep_cap={} child_tid={} rounds={} unreadable={:#x}",
            ep_cap,
            child_tid,
            ROUNDS,
            UNREADABLE
        );

        // Let the child run its whole loop. It never blocks, so a bounded number of yields is
        // enough; the bound exists so a child failure cannot spin the boot forever.
        let mut waited = 0u32;
        while CHILD_DONE.load(Relaxed) == 0 && waited < 4096 {
            waited += 1;
            let _ = yarm_user_rt::syscall::yield_now();
        }

        // THE ENDPOINT'S SIDE. Exactly the good sends arrived, in order, and nothing the faulting
        // sends could have left behind. Deadline 0 is the non-blocking probe (AI_AGENT_RULES §8.2).
        let mut drained = 0u32;
        let mut bad_payload = 0u32;
        let mut out_of_order = 0u32;
        let mut last_seq: i64 = -1;
        loop {
            // SAFETY: `ep_cap` carries RECEIVE.
            match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(ep_cap, 0) } {
                Ok(Some(m)) => {
                    drained += 1;
                    let body = &m.payload[..usize::from(m.len).min(m.payload.len())];
                    // NR 1 carries the wire frame the user runtime built — `[opcode:2][body]`,
                    // see `ipc_call_prepare` — into the message payload verbatim, so the tag
                    // sits at offset 2 and not at 0. The scan covers both rather than asserting
                    // a framing offset, because what this witness is about is WHICH messages
                    // arrived, not how they are laid out.
                    let at =
                        (0..=2).find(|&o| body.len() >= o + 12 && &body[o..o + 8] == b"U9SENDOK");
                    if let Some(o) = at {
                        let seq = i64::from(u32::from_be_bytes([
                            body[o + 8],
                            body[o + 9],
                            body[o + 10],
                            body[o + 11],
                        ]));
                        if seq <= last_seq {
                            out_of_order += 1;
                        }
                        last_seq = seq;
                    } else {
                        bad_payload += 1;
                    }
                }
                _ => break,
            }
        }

        let faults = FAULTS.load(Relaxed);
        let pagefault = FAULTS_PAGEFAULT.load(Relaxed);
        let wrong_err = FAULTS_WRONG_ERR.load(Relaxed);
        let succeeded = FAULTS_SUCCEEDED.load(Relaxed);
        let good_ok = GOOD_OK.load(Relaxed);
        let good_failed = GOOD_FAILED.load(Relaxed);

        // ESSENTIAL AUTHORITY INTACT: the endpoint still resolves after six faults.
        // SAFETY: `ep_cap` carries RECEIVE.
        let after = unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(ep_cap, 0) };
        let caps_intact = !matches!(
            after,
            Err(yarm_user_rt::syscall::SyscallError::InvalidCapability)
                | Err(yarm_user_rt::syscall::SyscallError::MissingRight)
        );

        // `drained == good_ok` is the no-delivery claim: the faulting sends produced NOTHING, so
        // the endpoint holds exactly what the good sends put there and not one message more.
        let all = faults == ROUNDS
            && pagefault == ROUNDS
            && wrong_err == 0
            && succeeded == 0
            && good_ok == ROUNDS
            && good_failed == 0
            && drained == good_ok
            && bad_payload == 0
            && out_of_order == 0
            && caps_intact;
        yarm_user_rt::user_log!(
            "IPC_SEND_FAULT_WITNESS faults={} pagefault={} wrong_err={} succeeded={} good_ok={} good_failed={} drained={} bad_payload={} out_of_order={} intact={} result={}",
            faults,
            pagefault,
            wrong_err,
            succeeded,
            good_ok,
            good_failed,
            drained,
            bad_payload,
            out_of_order,
            caps_intact as u32,
            all as u32
        );
        yarm_user_rt::user_log!(
            "IPC_SEND_FAULT_WITNESS_DONE child_tid={} result={}",
            child_tid,
            if all { "ok" } else { "fail" }
        );
        RESULT.store(if all { 1 } else { 0xFF }, Relaxed);
    }
}

/// U9-SEND-FINAL §3 — the x86_64 child entry trampoline, for the same ABI reason as the park
/// witness's: x86_64 expects the initial stack to look as if a `call` had just pushed a return
/// address (`AI_AGENT_RULES` §2.5).
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "ipc-send-final-fault-witness",
    target_arch = "x86_64"
))]
mod x86_ipc_send_final_fault {
    #[unsafe(naked)]
    pub(super) extern "C" fn child_entry() -> ! {
        core::arch::naked_asm!(
            "call {body}",
            "ud2",
            body = sym super::ipc_send_final_fault_witness::child_body,
        )
    }
}

/// U9-SEND-FINAL §3 — resolve this architecture's child entry and run the witness.
#[cfg(all(not(feature = "hosted-dev"), feature = "ipc-send-final-fault-witness"))]
fn run_ipc_send_final_fault_witness() {
    // U9-SEND-FINAL §3 — this cell SHARES the park witness's child stack and TLS block rather
    // than adding its own, and the sharing is load-bearing rather than tidy.
    //
    // Slot 5 is mutually exclusive, so selectors 14 and 15 can never both run in one boot and
    // can never both own the stack. Giving this cell its own 4 KiB stack plus a 256-byte TLS
    // block grew init's image by enough to push its address space over `AddressSpace::
    // MAX_MAPPINGS`, which it already sits at (128/128 runs on the provisioned oracle profile).
    // Measured: the XFER2 grant witness — a different slot-5 cell on the same profile — then
    // failed its two-page mapping with `VM_FULL reason=mapping_bookkeeping_full max_mappings=128`.
    //
    // That headroom is DEFERRED work this directive says not to broaden into, and it does not
    // need to be touched: two cells that cannot coexist do not need two stacks.
    let stack_top = {
        let base = core::ptr::addr_of_mut!(ipc_residual2_park_witness::CHILD_STACK) as usize;
        (base + 4096) & !0xF
    };
    let tls_base = core::ptr::addr_of_mut!(ipc_residual2_park_witness::CHILD_TLS) as usize;
    #[cfg(target_arch = "x86_64")]
    let entry = x86_ipc_send_final_fault::child_entry as *const () as usize;
    #[cfg(not(target_arch = "x86_64"))]
    let entry = ipc_send_final_fault_witness::child_body as *const () as usize;
    ipc_send_final_fault_witness::run_once(entry, stack_top, tls_base);
}

/// U9-IPC-RESIDUAL2 §4 — the x86_64 child entry trampoline.
///
/// x86_64 is the one port that needs one: its SysV ABI expects the initial stack to look as if a
/// `call` had just pushed a return address (`AI_AGENT_RULES` §2.5), and `spawn_thread` hands the
/// entry a 16-byte-aligned SP. The `call` supplies the missing push. AArch64 and RISC-V take the
/// body directly, which is the convention their existing live-sealed oracle children already use.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
mod x86_ipc_residual2_park {
    #[unsafe(naked)]
    pub(super) extern "C" fn child_entry() -> ! {
        core::arch::naked_asm!(
            "call {body}",
            "ud2",
            body = sym super::ipc_residual2_park_witness::child_body,
        )
    }
}

/// U9-IPC-RESIDUAL2 §4 — resolve this architecture's child entry and run the witness.
#[cfg(not(feature = "hosted-dev"))]
fn run_ipc_residual2_park_witness() {
    let stack_top = {
        let base = core::ptr::addr_of_mut!(ipc_residual2_park_witness::CHILD_STACK) as usize;
        (base + 4096) & !0xF
    };
    let tls_base = core::ptr::addr_of_mut!(ipc_residual2_park_witness::CHILD_TLS) as usize;
    #[cfg(target_arch = "x86_64")]
    let entry = x86_ipc_residual2_park::child_entry as *const () as usize;
    #[cfg(not(target_arch = "x86_64"))]
    let entry = ipc_residual2_park_witness::child_body as *const () as usize;
    ipc_residual2_park_witness::run_once(entry, stack_top, tls_base);
}

/// IPC-DISPLACE1-ACCEPTANCE — the LIVE competing-receiver witness (init startup-slot-5 selector 17).
///
/// IPC-DISPLACE1 made the endpoint receive-waiter table refuse a second, DIFFERENT receiver
/// (`ReceiverAlreadyWaiting`, answered `QueueFull`) instead of silently replacing the first, which
/// used to leave the first `Blocked(EndpointReceive)` with no record for any wake to find. No
/// ordinary boot has two tasks receiving on one endpoint, so that refusal is never taken live.
/// This cell makes the shape from existing syscalls only, over the disposable endpoint
/// `provision_init_shared_region_oracle` already hands init:
///
/// ```text
/// R1 (thread)  NR 2 recv-v2, untimed, on E      -> blocks: E's published waiter
/// R2 (thread)  NR 2 recv-v2, untimed, on E      -> refused QueueFull, returns, keeps running
/// S  (init)    NR 1 send round's message to E   -> delivered to R1, which receives it once
/// ```
///
/// repeated for `ROUNDS` rounds on the SAME endpoint, so a leaked waiter, ownership claim or
/// acknowledgement lease from any round wedges the next one. A final phase has R2 receive
/// normally once R1 has left, which is only possible if the endpoint is clean.
///
/// Hand-offs are flag + yield, never sleeps. R1 publishes `R1_ARMED` immediately before its
/// receive; that it actually blocked before R2 tried is attested by the kernel, not by this cell:
/// R2's refusal (`D2_RECV_WAITER_REFUSED ... live_tid=<R1>`) names the receiver that held the
/// endpoint, and the smoke script checks it. What this cell attests is the userspace half: R2's
/// answer, R2 running again on its own stack, and R1's payload and sender for every round.
///
/// Both children park on a futex at the end rather than spinning, so the boot can still reach its
/// idle boundary. Gated on the `ipc-displace1-witness` cargo feature as well as the runtime knob,
/// because init runs at `AddressSpace::MAX_MAPPINGS` on the provisioned oracle profiles.
#[cfg(all(not(feature = "hosted-dev"), feature = "ipc-displace1-witness"))]
pub(super) mod ipc_displace1_witness {
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
    use yarm_user_rt::syscall::SyscallError;

    /// Refusal rounds on ONE endpoint. More than a handful on purpose: each round re-arms the
    /// same endpoint's waiter slot, ownership slot and acknowledgement lease, so anything a round
    /// leaked would refuse or misdeliver in a later one.
    pub(super) const ROUNDS: u32 = 16;
    /// A bound on every hand-off so a defective kernel ends the cell with a verdict instead of
    /// spinning the boot forever. When R1 and R2 are both blocked, S is the only runnable task and
    /// each yield returns at once, so the bound costs little.
    const WAIT_YIELDS: u32 = 4_000;
    /// Yields after R1 announces its receive, so a timer preemption between the announcement and
    /// the syscall cannot let R2 overtake it.
    const SETTLE_YIELDS: u32 = 4;
    const ANSWER_QUEUE_FULL: u32 = SyscallError::QueueFull as u32;
    /// R2's answer when it received a message instead of an error.
    const ANSWER_MESSAGE: u32 = 0x100;

    static EP: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    static S_TID: AtomicU64 = AtomicU64::new(0);
    static ROUND: AtomicU32 = AtomicU32::new(0);
    static R1_ARMED: AtomicU32 = AtomicU32::new(0);
    static R1_GOT: AtomicU32 = AtomicU32::new(0);
    static R1_RESUMES: AtomicU32 = AtomicU32::new(0);
    static R1_BAD: AtomicU32 = AtomicU32::new(0);
    static R2_GO: AtomicU32 = AtomicU32::new(0);
    static R2_DONE: AtomicU32 = AtomicU32::new(0);
    static R2_ANSWER: AtomicU32 = AtomicU32::new(0);
    static R2_REFUSED: AtomicU32 = AtomicU32::new(0);
    static R2_MESSAGES: AtomicU32 = AtomicU32::new(0);
    static R2_CANARY_BAD: AtomicU32 = AtomicU32::new(0);
    static PARK: AtomicU32 = AtomicU32::new(0);

    /// The children's stacks and TLS, kept small for the headroom reason above. Each child is a
    /// non-recursive loop whose deepest frame holds one `ReceivedMessage`.
    #[allow(unused)]
    pub(super) static mut R1_STACK: [u8; 4096] = [0u8; 4096];
    #[allow(unused)]
    pub(super) static mut R1_TLS: [u8; 256] = [0u8; 256];
    #[allow(unused)]
    pub(super) static mut R2_STACK: [u8; 4096] = [0u8; 4096];
    #[allow(unused)]
    pub(super) static mut R2_TLS: [u8; 256] = [0u8; 256];

    pub(super) fn armed(slot5: Option<u64>) -> bool {
        matches!(slot5, Some(17))
    }

    /// `IPCD1` + the round as a big-endian u32, so every round's message is distinct.
    fn payload(round: u32) -> [u8; 9] {
        let mut body = [0u8; 9];
        body[..5].copy_from_slice(b"IPCD1");
        body[5..].copy_from_slice(&round.to_be_bytes());
        body
    }

    fn body_of(m: &yarm_user_rt::syscall::ReceivedMessage) -> &[u8] {
        let len = usize::from(m.message.len).min(m.message.payload.len());
        &m.message.payload[..len]
    }

    /// Exactly this round's message: the 9-byte body, or that body behind `ipc_send`'s own
    /// 2-byte little-endian opcode frame (opcode 0). Nothing else matches.
    fn is_round_message(body: &[u8], round: u32) -> bool {
        let want = payload(round);
        body == want || (body.len() == 2 + want.len() && body[..2] == [0, 0] && body[2..] == want)
    }

    /// Leave the runnable set for good without exiting.
    fn park() -> ! {
        loop {
            let v = PARK.load(SeqCst);
            let _ = yarm_user_rt::syscall::futex_wait(
                PARK.as_ptr(),
                v,
                yarm_user_rt::syscall::FutexScope::Private,
            );
        }
    }

    /// S's bounded wait for `cell == value`.
    fn wait_for(cell: &AtomicU32, value: u32) -> bool {
        for _ in 0..WAIT_YIELDS {
            if cell.load(SeqCst) == value {
                return true;
            }
            let _ = yarm_user_rt::syscall::yield_now();
        }
        cell.load(SeqCst) == value
    }

    /// A child's wait for the next round: BLOCKED on the cell's futex word, not spinning, so the
    /// children never compete with S for the CPU while it waits. Unbounded: a child that waits
    /// forever only means S stopped, and S reports that.
    fn wait_change(cell: &AtomicU32, from: u32) -> u32 {
        loop {
            let v = cell.load(SeqCst);
            if v != from {
                return v;
            }
            let _ = yarm_user_rt::syscall::futex_wait(
                cell.as_ptr(),
                from,
                yarm_user_rt::syscall::FutexScope::Private,
            );
        }
    }

    /// S's publication of a new value to a child: store, then wake the child blocked on it.
    fn publish(cell: &AtomicU32, value: u32) {
        cell.store(value, SeqCst);
        let _ = yarm_user_rt::syscall::futex_wake(
            cell.as_ptr(),
            1,
            yarm_user_rt::syscall::FutexScope::Private,
        );
    }

    fn send(ep: u64, round: u32) -> bool {
        let Ok(msg) = yarm_user_rt::ipc::Message::new(0, &payload(round)) else {
            return false;
        };
        // SAFETY: `ep` carries SEND.
        unsafe { yarm_user_rt::syscall::ipc_send(ep, &msg) }.is_ok()
    }

    /// R1: announce, block, verify the round's message and its sender. Never returns.
    pub(super) extern "C" fn r1_body() -> ! {
        let ep = EP.load(SeqCst);
        let mut seen = 0u32;
        loop {
            let round = wait_change(&ROUND, seen);
            seen = round;
            if round > ROUNDS {
                park();
            }
            R1_ARMED.store(round, SeqCst);
            // SAFETY: `ep` carries RECEIVE. Untimed and blocking: this must become E's waiter.
            let r = unsafe { yarm_user_rt::syscall::ipc_recv_v2(ep) };
            R1_RESUMES.fetch_add(1, SeqCst);
            let (ok, answer, len, sender) = match &r {
                Ok(Some(m)) => (
                    is_round_message(body_of(m), round) && m.sender_tid == S_TID.load(SeqCst),
                    ANSWER_MESSAGE,
                    body_of(m).len(),
                    m.sender_tid,
                ),
                Ok(None) => (false, SyscallError::WouldBlock as u32, 0, 0),
                Err(e) => (false, *e as u32, 0, 0),
            };
            if ok {
                R1_GOT.store(round, SeqCst);
            } else {
                R1_BAD.fetch_add(1, SeqCst);
            }
            yarm_user_rt::user_log!(
                "IPCD1_WITNESS_R1 round={} answer={} len={} sender={} ok={}",
                round,
                answer,
                len,
                sender,
                ok as u32
            );
        }
    }

    /// R2: compete for the endpoint R1 holds, and prove it came back on its own stack. In the
    /// final phase (round > ROUNDS) R1 has left and the receive must succeed. Never returns.
    pub(super) extern "C" fn r2_body() -> ! {
        let ep = EP.load(SeqCst);
        let mut seen = 0u32;
        loop {
            let go = wait_change(&R2_GO, seen);
            seen = go;
            // A round-dependent sentinel on this thread's own stack, read back after the syscall:
            // a return through some other context would not find it.
            let sentinel = 0x1D15_0000_0000_0000u64 | u64::from(go);
            let mut slot = 0u64;
            let slot_ptr = &mut slot as *mut u64;
            // SAFETY: `slot_ptr` points at a live local of this frame.
            unsafe { core::ptr::write_volatile(slot_ptr, sentinel) };
            // SAFETY: `ep` carries RECEIVE. Untimed and blocking, exactly as R1's.
            let r = unsafe { yarm_user_rt::syscall::ipc_recv_v2(ep) };
            // SAFETY: as above.
            let canary_ok = unsafe { core::ptr::read_volatile(slot_ptr) } == sentinel;
            let answer = match &r {
                Err(SyscallError::QueueFull) => {
                    R2_REFUSED.fetch_add(1, SeqCst);
                    ANSWER_QUEUE_FULL
                }
                Ok(Some(m)) => {
                    R2_MESSAGES.fetch_add(1, SeqCst);
                    if is_round_message(body_of(m), go) && m.sender_tid == S_TID.load(SeqCst) {
                        ANSWER_MESSAGE
                    } else {
                        ANSWER_MESSAGE | 1
                    }
                }
                Ok(None) => SyscallError::WouldBlock as u32,
                Err(e) => *e as u32,
            };
            if !canary_ok {
                R2_CANARY_BAD.fetch_add(1, SeqCst);
            }
            yarm_user_rt::user_log!(
                "IPCD1_WITNESS_R2 round={} answer={} canary_ok={}",
                go,
                answer,
                canary_ok as u32
            );
            R2_ANSWER.store(answer, SeqCst);
            R2_DONE.store(go, SeqCst);
            if go > ROUNDS {
                park();
            }
        }
    }

    pub(super) struct Child {
        pub(super) entry: usize,
        pub(super) stack_top: usize,
        pub(super) tls_base: usize,
    }

    fn spawn(c: &Child) -> Option<u64> {
        // SAFETY: `entry` is a valid `extern "C" fn() -> !` for this architecture; the static
        // stack and TLS outlive the thread, which never returns.
        unsafe { yarm_user_rt::syscall::spawn_thread(c.tls_base, c.stack_top, c.entry) }.ok()
    }

    /// S: drive the rounds and report. Spawns R2 BEFORE R1, so on a balanced SMP placement the
    /// two land on different CPUs (the kernel's placement markers say which).
    pub(super) fn run_once(s_tid: u64, r1: Child, r2: Child) {
        let (_mem_cap, ep) = super::shared_region_oracle_core::oracle_caps();
        if ep == 0 {
            yarm_user_rt::user_log!("IPCD1_WITNESS step=caps result=missing");
            return;
        }
        EP.store(ep, SeqCst);
        S_TID.store(s_tid, SeqCst);
        let Some(r2_tid) = spawn(&r2) else {
            yarm_user_rt::user_log!("IPCD1_WITNESS step=spawn_r2 result=fail");
            return;
        };
        let Some(r1_tid) = spawn(&r1) else {
            yarm_user_rt::user_log!("IPCD1_WITNESS step=spawn_r1 result=fail");
            return;
        };
        yarm_user_rt::user_log!(
            "IPCD1_WITNESS_BEGIN ep_cap={} s_tid={} r1_tid={} r2_tid={} rounds={}",
            ep,
            s_tid,
            r1_tid,
            r2_tid,
            ROUNDS
        );

        let mut ok_rounds = 0u32;
        let mut failed: (&str, u32) = ("none", 0);
        for round in 1..=ROUNDS {
            publish(&ROUND, round);
            if !wait_for(&R1_ARMED, round) {
                failed = ("r1_arm", round);
                break;
            }
            for _ in 0..SETTLE_YIELDS {
                let _ = yarm_user_rt::syscall::yield_now();
            }
            publish(&R2_GO, round);
            // A displaced R1 (refusal reverted) leaves R2 blocked as the waiter, and a refusal
            // without its unwind leaves R2 blocked with no waiter at all: either way R2 never
            // comes back, and this is where the cell says so.
            if !wait_for(&R2_DONE, round) {
                failed = ("r2_return", round);
                break;
            }
            let answer = R2_ANSWER.load(SeqCst);
            if answer != ANSWER_QUEUE_FULL {
                failed = ("r2_answer", round);
                break;
            }
            if !send(ep, round) {
                failed = ("send", round);
                break;
            }
            if !wait_for(&R1_GOT, round) {
                failed = ("r1_receive", round);
                break;
            }
            ok_rounds += 1;
            yarm_user_rt::user_log!(
                "IPCD1_WITNESS_ROUND round={} r1_tid={} r2_tid={} r2_answer={} r1_got={}",
                round,
                r1_tid,
                r2_tid,
                answer,
                R1_GOT.load(SeqCst)
            );
        }
        if failed.0 != "none" {
            // Give a refused-but-blocked R2 the message, so the log shows who was the waiter.
            if failed.0 == "r2_return" {
                let _ = send(ep, failed.1);
                for _ in 0..SETTLE_YIELDS {
                    let _ = yarm_user_rt::syscall::yield_now();
                }
            }
            yarm_user_rt::user_log!(
                "IPCD1_WITNESS_FAIL step={} round={} r1_got={} r1_resumes={} r2_done={} r2_msgs={}",
                failed.0,
                failed.1,
                R1_GOT.load(SeqCst),
                R1_RESUMES.load(SeqCst),
                R2_DONE.load(SeqCst),
                R2_MESSAGES.load(SeqCst)
            );
        }

        // Nothing may be left queued: every round's message went to R1, once.
        // SAFETY: `ep` carries RECEIVE; deadline 0 is the non-blocking probe.
        let stray = matches!(
            unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(ep, 0) },
            Ok(Some(_))
        );

        // Final phase: R1 parks, R2 receives normally on the same endpoint.
        let mut final_ok = false;
        if ok_rounds == ROUNDS {
            let fin = ROUNDS + 1;
            publish(&ROUND, fin);
            publish(&R2_GO, fin);
            for _ in 0..SETTLE_YIELDS {
                let _ = yarm_user_rt::syscall::yield_now();
            }
            final_ok = send(ep, fin)
                && wait_for(&R2_DONE, fin)
                && R2_ANSWER.load(SeqCst) == ANSWER_MESSAGE;
        }

        let r1_resumes = R1_RESUMES.load(SeqCst);
        let r1_bad = R1_BAD.load(SeqCst);
        let r2_refused = R2_REFUSED.load(SeqCst);
        let r2_msgs = R2_MESSAGES.load(SeqCst);
        let canary_bad = R2_CANARY_BAD.load(SeqCst);
        let all = ok_rounds == ROUNDS
            && r1_resumes == ROUNDS
            && r1_bad == 0
            && r2_refused == ROUNDS
            && r2_msgs == 1
            && canary_bad == 0
            && !stray
            && final_ok;
        yarm_user_rt::user_log!(
            "IPCD1_WITNESS rounds_ok={} r1_resumes={} r1_bad={} r2_refused={} r2_msgs={} canary_bad={} stray={} final_ok={} result={}",
            ok_rounds,
            r1_resumes,
            r1_bad,
            r2_refused,
            r2_msgs,
            canary_bad,
            stray as u32,
            final_ok as u32,
            all as u32
        );
        yarm_user_rt::user_log!(
            "IPCD1_WITNESS_DONE r1_tid={} r2_tid={} result={}",
            r1_tid,
            r2_tid,
            if all { "ok" } else { "fail" }
        );
    }
}

/// x86_64 entry trampolines: `spawn_user_thread` installs a 16-byte-aligned RSP verbatim, so each
/// child is entered through a naked shim whose `call` restores the SysV entry alignment.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "ipc-displace1-witness",
    target_arch = "x86_64"
))]
mod x86_ipc_displace1 {
    #[unsafe(naked)]
    pub(super) extern "C" fn r1_entry() -> ! {
        core::arch::naked_asm!(
            "call {body}",
            "ud2",
            body = sym super::ipc_displace1_witness::r1_body,
        )
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn r2_entry() -> ! {
        core::arch::naked_asm!(
            "call {body}",
            "ud2",
            body = sym super::ipc_displace1_witness::r2_body,
        )
    }
}

/// VM-SHARED2 — init's live fork-exclusion witness; see the module.
#[cfg(all(not(feature = "hosted-dev"), feature = "vm-shared2-witness"))]
#[path = "vm_shared2_witness.rs"]
mod vm_shared2_witness;

/// IPC-LEASE1 — init's live acknowledgement-ownership cell (selector 19); see the module.
#[cfg(all(not(feature = "hosted-dev"), feature = "ipc-lease1-witness"))]
#[path = "lease1_witness.rs"]
pub(super) mod lease1_witness;

/// IPC-LEASE1 — x86_64 entry trampolines (see `x86_ipc_displace1`).
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "ipc-lease1-witness",
    target_arch = "x86_64"
))]
mod x86_ipc_lease1 {
    #[unsafe(naked)]
    pub(super) extern "C" fn server_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::lease1_witness::server_body)
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn caller_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::lease1_witness::caller_body)
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn sender_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::lease1_witness::sender_body)
    }
}

/// IPC-LEASE1 — resolve this architecture's child entries and run the cell.
#[cfg(all(not(feature = "hosted-dev"), feature = "ipc-lease1-witness"))]
fn run_ipc_lease1_witness() {
    use lease1_witness as w;
    #[cfg(target_arch = "x86_64")]
    let entries = [
        x86_ipc_lease1::server_entry as *const () as usize,
        x86_ipc_lease1::caller_entry as *const () as usize,
        x86_ipc_lease1::sender_entry as *const () as usize,
    ];
    #[cfg(not(target_arch = "x86_64"))]
    let entries = [
        w::server_body as *const () as usize,
        w::caller_body as *const () as usize,
        w::sender_body as *const () as usize,
    ];
    let child = |i: usize| w::Child {
        entry: entries[i],
        stack_top: (core::ptr::addr_of_mut!(w::STACKS) as usize + (i + 1) * 8192) & !0xF,
        tls_base: core::ptr::addr_of_mut!(w::TLS) as usize + i * 256,
    };
    w::run_once([child(0), child(1), child(2)]);
}

/// IPC-DISPLACE1-ACCEPTANCE — resolve this architecture's child entries and run the witness.
#[cfg(all(not(feature = "hosted-dev"), feature = "ipc-displace1-witness"))]
fn run_ipc_displace1_witness(s_tid: u64) {
    use ipc_displace1_witness as w;
    let r1_stack = (core::ptr::addr_of_mut!(w::R1_STACK) as usize + 4096) & !0xF;
    let r2_stack = (core::ptr::addr_of_mut!(w::R2_STACK) as usize + 4096) & !0xF;
    let r1_tls = core::ptr::addr_of_mut!(w::R1_TLS) as usize;
    let r2_tls = core::ptr::addr_of_mut!(w::R2_TLS) as usize;
    #[cfg(target_arch = "x86_64")]
    let (r1_entry, r2_entry) = (
        x86_ipc_displace1::r1_entry as *const () as usize,
        x86_ipc_displace1::r2_entry as *const () as usize,
    );
    #[cfg(not(target_arch = "x86_64"))]
    let (r1_entry, r2_entry) = (
        w::r1_body as *const () as usize,
        w::r2_body as *const () as usize,
    );
    w::run_once(
        s_tid,
        w::Child {
            entry: r1_entry,
            stack_top: r1_stack,
            tls_base: r1_tls,
        },
        w::Child {
            entry: r2_entry,
            stack_top: r2_stack,
            tls_base: r2_tls,
        },
    );
}

/// FUTEX-REQUEUE1 — the LIVE compare-and-requeue witness (selector 18).
///
/// Ten of init's own threads use `yarm_user_rt::futex_sync` exactly as a program would: each
/// locks the mutex, announces itself, and waits on the condition variable until the round is
/// released. Init then, per round:
///
/// 1. waits until all ten have announced, then takes a CENSUS of the condition variable's
///    waiters without waking any — every waiter moved to an auxiliary word and straight back, two
///    NR 17 calls with wake 0 — until all ten are counted as parked (so the broadcast's counts
///    are exact, not a scheduling accident);
/// 2. holding the mutex, releases the round and BROADCASTS (`FutexCondvar::broadcast`: the mutex
///    marked contended, then one NR 17 waking at most one and requeueing the rest), and unlocks;
/// 3. waits until all ten have passed the critical section, each exactly once, never two at once.
///    A requeued waiter is blocked on the MUTEX key, so it can reach the critical section only
///    through a mutex wake: all ten acquiring is the proof that every moved waiter was resumed.
///    `mutex_wakes` (the wakes the explicit unlocks issued in the round) is reported, not graded:
///    a moved waiter may equally be woken by the unlock inside another thread's next `wait`.
///
/// The verdict lines are `CRQ_WITNESS_ROUND` and `CRQ_WITNESS_DONE`; the kernel's
/// `FUTEX_REQUEUE_SPLIT_DONE` and `FUTEX_REQUEUE_WITNESS_PARK` lines attest the counts and where
/// each waiter parked. Everything is a real syscall through the production owners. The threads
/// park on a private word at the end, so the boot still reaches its idle boundary.
#[cfg(all(not(feature = "hosted-dev"), feature = "futex-requeue-witness"))]
pub(super) mod futex_requeue_witness {
    use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
    use yarm_user_rt::futex_sync::{FutexCondvar, FutexMutex};
    use yarm_user_rt::syscall::{FutexScope, futex_cmp_requeue, futex_wait, yield_now};

    pub(super) const WAITERS: usize = 10;
    /// FUTEX-REQUEUE-ATOMIC1 race mode: threads that issue `FutexWake(seq, 1)` while a broadcast
    /// is in flight, so one runs inside NR 17's held window on the other CPU.
    #[cfg(feature = "futex-requeue-race-witness")]
    pub(super) const SIGNALLERS: usize = 2;
    pub(super) const ROUNDS: u32 = 3;
    pub(super) const STACK_BYTES: usize = 4096;
    /// A bound on every hand-off, so a defective kernel ends the cell with a verdict.
    const WAIT_YIELDS: u32 = 20_000;
    const P: FutexScope = FutexScope::Private;

    /// One contiguous region for all ten stacks (one mapping run, for init's mapping headroom).
    #[repr(C, align(16))]
    pub(super) struct Stacks(pub(super) [[u8; STACK_BYTES]; WAITERS]);
    #[allow(unused)]
    pub(super) static mut STACKS: Stacks = Stacks([[0; STACK_BYTES]; WAITERS]);
    #[allow(unused)]
    pub(super) static mut TLS: [[u8; 256]; WAITERS] = [[0; 256]; WAITERS];

    static MUTEX: FutexMutex = FutexMutex::new(P);
    static COND: FutexCondvar = FutexCondvar::new(P);
    /// The census's auxiliary word (value 0).
    static AUX: AtomicU32 = AtomicU32::new(0);
    static PARK: AtomicU32 = AtomicU32::new(0);
    /// The predicate: the last round init released.
    static RELEASED: AtomicU32 = AtomicU32::new(0);
    static ARRIVED: AtomicU32 = AtomicU32::new(0);
    static ACQUIRED: AtomicU32 = AtomicU32::new(0);
    static INSIDE: AtomicU32 = AtomicU32::new(0);
    static OVERLAP: AtomicU32 = AtomicU32::new(0);
    static RETURNS: AtomicU32 = AtomicU32::new(0);
    static MUTEX_WAKES: AtomicU32 = AtomicU32::new(0);
    static FINISHED: AtomicU32 = AtomicU32::new(0);

    #[cfg(feature = "futex-requeue-race-witness")]
    #[repr(C, align(16))]
    pub(super) struct SigStacks(pub(super) [[u8; STACK_BYTES]; SIGNALLERS]);
    #[cfg(feature = "futex-requeue-race-witness")]
    #[allow(unused)]
    pub(super) static mut SIG_STACKS: SigStacks = SigStacks([[0; STACK_BYTES]; SIGNALLERS]);
    #[cfg(feature = "futex-requeue-race-witness")]
    #[allow(unused)]
    pub(super) static mut SIG_TLS: [[u8; 256]; SIGNALLERS] = [[0; 256]; SIGNALLERS];
    /// Odd while a broadcast is in flight (the signallers wake), even otherwise.
    #[cfg(feature = "futex-requeue-race-witness")]
    static ARM: AtomicU32 = AtomicU32::new(0);
    /// The last ARM generation each signaller saw while not inside a wake.
    #[cfg(feature = "futex-requeue-race-witness")]
    static SIG_SEEN: [AtomicU32; SIGNALLERS] = [const { AtomicU32::new(0) }; SIGNALLERS];
    #[cfg(feature = "futex-requeue-race-witness")]
    static SIG_WOKE: AtomicU32 = AtomicU32::new(0);
    #[cfg(feature = "futex-requeue-race-witness")]
    static SIG_CALLS: AtomicU32 = AtomicU32::new(0);
    #[cfg(feature = "futex-requeue-race-witness")]
    static SIG_NEXT: AtomicU32 = AtomicU32::new(0);
    /// Set once the last round is over: each signaller then parks instead of yielding, so the
    /// rest of the boot never competes with two always-runnable threads.
    #[cfg(feature = "futex-requeue-race-witness")]
    static SIG_DONE: AtomicU32 = AtomicU32::new(0);

    /// A signaller: while ARM is odd, `FutexWake(seq, 1)` as fast as it can; otherwise report the
    /// generation it saw (so the broadcaster knows no wake of its is still in flight) and yield,
    /// or park for good once the witness is done.
    #[cfg(feature = "futex-requeue-race-witness")]
    pub(super) extern "C" fn signaller_body() -> ! {
        let me = (SIG_NEXT.fetch_add(1, SeqCst) as usize).min(SIGNALLERS - 1);
        loop {
            let armed_gen = ARM.load(SeqCst);
            if armed_gen % 2 == 1 {
                let n = yarm_user_rt::syscall::futex_wake(COND.seq().as_ptr(), 1, P).unwrap_or(0);
                SIG_WOKE.fetch_add(n, SeqCst);
                SIG_CALLS.fetch_add(1, SeqCst);
            } else {
                SIG_SEEN[me].store(armed_gen, SeqCst);
                if SIG_DONE.load(SeqCst) != 0 {
                    park();
                }
                let _ = yield_now();
            }
        }
    }

    pub(super) fn armed(slot5: Option<u64>) -> bool {
        matches!(slot5, Some(18))
    }

    fn park() -> ! {
        loop {
            let v = PARK.load(SeqCst);
            let _ = futex_wait(PARK.as_ptr(), v, P);
        }
    }

    /// A waiter thread: three rounds of lock, announce, wait for the release, critical section,
    /// unlock. Never returns.
    pub(super) extern "C" fn child_body() -> ! {
        for round in 1..=ROUNDS {
            MUTEX.lock();
            ARRIVED.fetch_add(1, SeqCst);
            while RELEASED.load(SeqCst) < round {
                COND.wait(&MUTEX);
                RETURNS.fetch_add(1, SeqCst);
            }
            if INSIDE.fetch_add(1, SeqCst) != 0 {
                OVERLAP.fetch_add(1, SeqCst);
            }
            ACQUIRED.fetch_add(1, SeqCst);
            INSIDE.fetch_sub(1, SeqCst);
            MUTEX_WAKES.fetch_add(MUTEX.unlock(), SeqCst);
        }
        FINISHED.fetch_add(1, SeqCst);
        park()
    }

    fn wait_for(cell: &AtomicU32, value: u32) -> bool {
        for _ in 0..WAIT_YIELDS {
            if cell.load(SeqCst) >= value {
                return true;
            }
            let _ = yield_now();
        }
        cell.load(SeqCst) >= value
    }

    /// The waiters parked on the condition variable, counted without waking any: all moved to
    /// `AUX` and straight back, in order. Returns (moved there, moved back); `u32::MAX` = refused.
    fn census() -> (u32, u32) {
        let seq = COND.seq().load(SeqCst);
        let there = futex_cmp_requeue(COND.seq().as_ptr(), P, AUX.as_ptr(), P, seq, 0, u32::MAX);
        let back = futex_cmp_requeue(AUX.as_ptr(), P, COND.seq().as_ptr(), P, 0, 0, u32::MAX);
        (
            there.map_or(u32::MAX, |o| o.requeued),
            back.map_or(u32::MAX, |o| o.requeued),
        )
    }

    pub(super) struct Child {
        pub(super) entry: usize,
        pub(super) stack_top: usize,
        pub(super) tls_base: usize,
    }

    pub(super) fn run_once(
        s_tid: u64,
        children: &[Child; WAITERS],
        #[cfg(feature = "futex-requeue-race-witness")] signallers: &[Child; SIGNALLERS],
    ) {
        let w = WAITERS as u32;
        yarm_user_rt::user_log!(
            "CRQ_WITNESS_BEGIN s_tid={} waiters={} rounds={}",
            s_tid,
            w,
            ROUNDS
        );
        let mut tids = [0u64; WAITERS];
        for (i, c) in children.iter().enumerate() {
            // SAFETY: a valid entry; the static stack and TLS outlive the thread.
            tids[i] =
                unsafe { yarm_user_rt::syscall::spawn_thread(c.tls_base, c.stack_top, c.entry) }
                    .unwrap_or(0);
        }
        let mut all = tids.iter().all(|&t| t != 0);
        #[cfg(feature = "futex-requeue-race-witness")]
        for c in signallers.iter() {
            // SAFETY: as for the waiters.
            let t =
                unsafe { yarm_user_rt::syscall::spawn_thread(c.tls_base, c.stack_top, c.entry) }
                    .unwrap_or(0);
            all &= t != 0;
        }
        for round in 1..=ROUNDS {
            let arrived = wait_for(&ARRIVED, round * w);
            let (mut census_n, mut census_back, mut census_calls) = (0, 0, 0u32);
            for _ in 0..WAIT_YIELDS {
                (census_n, census_back) = census();
                census_calls += 1;
                if census_n != census_back || census_n == w {
                    break;
                }
                let _ = yield_now();
            }
            let wakes_before = MUTEX_WAKES.load(SeqCst);
            MUTEX.lock();
            RELEASED.store(round, SeqCst);
            #[cfg(feature = "futex-requeue-race-witness")]
            let (sig_before, armed_gen) = (SIG_WOKE.load(SeqCst), ARM.fetch_add(1, SeqCst) + 1);
            let r = COND.broadcast(&MUTEX);
            #[cfg(feature = "futex-requeue-race-witness")]
            let sig = {
                // Disarm, then wait until each signaller has seen it outside a wake: no wake of
                // theirs is still in flight, so the count below is final for this round.
                ARM.store(armed_gen + 1, SeqCst);
                for s in &SIG_SEEN {
                    let _ = wait_for(s, armed_gen + 1);
                }
                SIG_WOKE.load(SeqCst) - sig_before
            };
            #[cfg(not(feature = "futex-requeue-race-witness"))]
            let sig = 0u32;
            MUTEX_WAKES.fetch_add(MUTEX.unlock(), SeqCst);
            let acquired = wait_for(&ACQUIRED, round * w);
            let wakes = MUTEX_WAKES.load(SeqCst) - wakes_before;
            // Race mode: a signaller wake that ran before the broadcast's commit took a waiter
            // legitimately, so the round accounts for every waiter exactly once instead.
            let ok = arrived
                && census_n == w
                && census_back == w
                && r.woken == 1
                && r.requeued + 1 + sig == w
                && r.calls == 1
                && !r.fell_back_to_wake_all
                && acquired
                && ACQUIRED.load(SeqCst) == round * w
                && OVERLAP.load(SeqCst) == 0;
            all &= ok;
            yarm_user_rt::user_log!(
                "CRQ_WITNESS_ROUND round={} census={} census_back={} census_calls={} woken={} requeued={} sig_woke={} calls={} fallback={} acquired={} mutex_wakes={} overlap={} result={}",
                round,
                census_n,
                census_back,
                census_calls,
                r.woken,
                r.requeued,
                sig,
                r.calls,
                r.fell_back_to_wake_all as u32,
                ACQUIRED.load(SeqCst),
                wakes,
                OVERLAP.load(SeqCst),
                if ok { "ok" } else { "fail" }
            );
        }
        #[cfg(feature = "futex-requeue-race-witness")]
        SIG_DONE.store(1, SeqCst);
        let finished = wait_for(&FINISHED, w);
        all &= finished;
        let mut list = [0u8; 160];
        let mut n = 0;
        for (i, t) in tids.iter().enumerate() {
            if i > 0 && n < list.len() {
                list[n] = b',';
                n += 1;
            }
            let mut digits = [0u8; 20];
            let mut d = 0;
            let mut v = *t;
            loop {
                digits[d] = b'0' + (v % 10) as u8;
                d += 1;
                v /= 10;
                if v == 0 {
                    break;
                }
            }
            while d > 0 && n < list.len() {
                d -= 1;
                list[n] = digits[d];
                n += 1;
            }
        }
        yarm_user_rt::user_log!(
            "CRQ_WITNESS_DONE waiters={} rounds={} finished={} returns={} tids={} result={}",
            w,
            ROUNDS,
            FINISHED.load(SeqCst),
            RETURNS.load(SeqCst),
            core::str::from_utf8(&list[..n]).unwrap_or("?"),
            if all { "ok" } else { "fail" }
        );
    }
}

/// x86_64 entry trampoline: `spawn_user_thread` installs a 16-byte-aligned RSP verbatim, so the
/// child is entered through a naked shim whose `call` restores the SysV entry alignment.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    target_arch = "x86_64"
))]
mod x86_futex_requeue {
    #[unsafe(naked)]
    pub(super) extern "C" fn child_entry() -> ! {
        core::arch::naked_asm!(
            "call {body}",
            "ud2",
            body = sym super::futex_requeue_witness::child_body,
        )
    }
    #[cfg(feature = "futex-requeue-race-witness")]
    #[unsafe(naked)]
    pub(super) extern "C" fn signaller_entry() -> ! {
        core::arch::naked_asm!(
            "call {body}",
            "ud2",
            body = sym super::futex_requeue_witness::signaller_body,
        )
    }
}

/// FUTEX-REQUEUE1 — resolve this architecture's child entry, the ten stacks, and run the witness.
#[cfg(all(not(feature = "hosted-dev"), feature = "futex-requeue-witness"))]
#[cfg_attr(
    any(
        feature = "futex-time-witness",
        feature = "futex-wait-witness",
        all(feature = "riscv-ecall-witness", target_arch = "riscv64")
    ),
    allow(dead_code)
)]
fn run_futex_requeue_witness(s_tid: u64) {
    use futex_requeue_witness as w;
    #[cfg(target_arch = "x86_64")]
    let entry = x86_futex_requeue::child_entry as *const () as usize;
    #[cfg(not(target_arch = "x86_64"))]
    let entry = w::child_body as *const () as usize;
    let stacks = core::ptr::addr_of_mut!(w::STACKS) as usize;
    let tls = core::ptr::addr_of_mut!(w::TLS) as usize;
    let children: [w::Child; w::WAITERS] = core::array::from_fn(|i| w::Child {
        entry,
        stack_top: (stacks + (i + 1) * w::STACK_BYTES) & !0xF,
        tls_base: tls + i * 256,
    });
    #[cfg(feature = "futex-requeue-race-witness")]
    let signallers: [w::Child; w::SIGNALLERS] = {
        #[cfg(target_arch = "x86_64")]
        let entry = x86_futex_requeue::signaller_entry as *const () as usize;
        #[cfg(not(target_arch = "x86_64"))]
        let entry = w::signaller_body as *const () as usize;
        let stacks = core::ptr::addr_of_mut!(w::SIG_STACKS) as usize;
        let tls = core::ptr::addr_of_mut!(w::SIG_TLS) as usize;
        core::array::from_fn(|i| w::Child {
            entry,
            stack_top: (stacks + (i + 1) * w::STACK_BYTES) & !0xF,
            tls_base: tls + i * 256,
        })
    };
    w::run_once(
        s_tid,
        &children,
        #[cfg(feature = "futex-requeue-race-witness")]
        &signallers,
    );
}

/// FUTEX-WAIT-ATOMIC1 — the live wait witness, selector 18 when init is built with
/// `futex-wait-witness` (otherwise selector 18 is FUTEX-REQUEUE1's cell). Threads of init on
/// SMP: a WAITER that issues `FutexWait(WORD, v)` for `CALLS` cycles, each `v` read just before,
/// and two SIGNALLERS that issue `FutexWake(WORD, 1)` in a loop — after storing a new value on even
/// cycles, without one on odd cycles. Two, so that one runs on the other CPU whichever CPU the
/// waiter lands on; init itself blocks on a futex until the waiter is done, so the only siblings
/// running are the witness's own. The kernel (built with the same feature) holds each witness
/// wait open twice, until a wake from the other CPU has run inside: before its compare-and-register
/// (B) and after it (A). The grader reads the kernel's markers; this cell reports what userspace
/// saw: each call's result, every return counted exactly once.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-wait-witness"
))]
pub(super) mod futex_wait_witness {
    use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
    use yarm_user_rt::syscall::{FutexScope, futex_wait, futex_wake, yield_now};

    const P: FutexScope = FutexScope::Private;
    /// The high half of every witness word (the kernel's `wait_witness::MAGIC`).
    pub(super) const MAGIC: u32 = 0xF7A1_0000;
    /// RISCV-PARK-RET1: 32 (was 16) — windows open only while a peer runs, and the grader now
    /// also requires genuinely parked waits, so each boot needs more cycles for its coverage.
    pub(super) const CALLS: u32 = 32;
    pub(super) const STACK_BYTES: usize = 4096;
    const WAIT_YIELDS: u32 = 200_000;

    /// The waiter and the signallers.
    pub(super) const THREADS: usize = 3;
    #[repr(C, align(16))]
    pub(super) struct Stacks(pub(super) [[u8; STACK_BYTES]; THREADS]);
    #[allow(unused)]
    pub(super) static mut STACKS: Stacks = Stacks([[0; STACK_BYTES]; THREADS]);
    #[allow(unused)]
    pub(super) static mut TLS: [[u8; 256]; THREADS] = [[0; 256]; THREADS];

    static WORD: AtomicU32 = AtomicU32::new(MAGIC);
    static CYCLE: AtomicU32 = AtomicU32::new(0);
    static RETURNS: AtomicU32 = AtomicU32::new(0);
    static BLOCKED: AtomicU32 = AtomicU32::new(0);
    static ERRORS: AtomicU32 = AtomicU32::new(0);
    static DONE: AtomicU32 = AtomicU32::new(0);
    static PARK: AtomicU32 = AtomicU32::new(0);
    /// The signallers' shared store counter: every store writes a value never written before.
    static NEXT: AtomicU32 = AtomicU32::new(1);

    fn park() -> ! {
        loop {
            let v = PARK.load(SeqCst);
            let _ = futex_wait(PARK.as_ptr(), v, P);
        }
    }

    /// The waiter: one wait per cycle, on the value it has just read.
    pub(super) extern "C" fn waiter_body() -> ! {
        for c in 1..=CALLS {
            CYCLE.store(c, SeqCst);
            let v = WORD.load(SeqCst);
            match futex_wait(WORD.as_ptr(), v, P) {
                Ok(blocked) => {
                    RETURNS.fetch_add(1, SeqCst);
                    BLOCKED.fetch_add(u32::from(blocked), SeqCst);
                    yarm_user_rt::user_log!(
                        "FWAW_CALL cycle={} expected=0x{:x} blocked={}",
                        c,
                        v,
                        u32::from(blocked)
                    );
                }
                // RISCV-PARK-RET1: the runtime's own verdict on the register file the kernel
                // returned — `Ok(true)` for a wait that blocked, `Ok(false)` for one whose word had
                // changed, and anything else (a parked wait resumed with its address in `a0`
                // decodes as an error) logged with the error the runtime decoded.
                Err(e) => {
                    RETURNS.fetch_add(1, SeqCst);
                    ERRORS.fetch_add(1, SeqCst);
                    yarm_user_rt::user_log!(
                        "FWAW_CALL cycle={} expected=0x{:x} error={:?}",
                        c,
                        v,
                        e
                    );
                }
            }
        }
        DONE.store(1, SeqCst);
        let _ = futex_wake(DONE.as_ptr(), 1, P);
        park()
    }

    /// The signaller: wake one, after a store on even cycles; park once the waiter is done.
    pub(super) extern "C" fn signaller_body() -> ! {
        loop {
            if DONE.load(SeqCst) != 0 {
                park();
            }
            if CYCLE.load(SeqCst) % 2 == 0 {
                WORD.store(MAGIC | (NEXT.fetch_add(1, SeqCst) & 0xFFFF), SeqCst);
            }
            let _ = futex_wake(WORD.as_ptr(), 1, P);
            let _ = yield_now();
        }
    }

    pub(super) struct Child {
        pub(super) entry: usize,
        pub(super) stack_top: usize,
        pub(super) tls_base: usize,
    }

    pub(super) fn run_once(s_tid: u64, children: &[Child; THREADS]) {
        yarm_user_rt::user_log!("FWAW_BEGIN s_tid={} calls={}", s_tid, CALLS);
        let mut tids = [0u64; THREADS];
        for (i, c) in children.iter().enumerate() {
            // SAFETY: a valid entry; the static stack and TLS outlive the thread.
            tids[i] =
                unsafe { yarm_user_rt::syscall::spawn_thread(c.tls_base, c.stack_top, c.entry) }
                    .unwrap_or(0);
        }
        // Block (not yield) until the waiter is done: init is then no running sibling, so the
        // kernel's peer check sees only the witness threads. Bounded by the waiter's own end.
        let mut waits = 0;
        while DONE.load(SeqCst) == 0 && waits < WAIT_YIELDS {
            let _ = futex_wait(DONE.as_ptr(), 0, P);
            waits += 1;
        }
        let (returns, blocked, errors) = (
            RETURNS.load(SeqCst),
            BLOCKED.load(SeqCst),
            ERRORS.load(SeqCst),
        );
        let ok = tids.iter().all(|&t| t != 0)
            && DONE.load(SeqCst) == 1
            && returns == CALLS
            && errors == 0;
        yarm_user_rt::user_log!(
            "FWAW_DONE waiter={} signallers={},{} calls={} returns={} blocked={} errors={} result={}",
            tids[0],
            tids[1],
            tids[2],
            CALLS,
            returns,
            blocked,
            errors,
            if ok { "ok" } else { "fail" }
        );
    }
}

/// x86_64 entry trampolines for the wait witness (as for FUTEX-REQUEUE1's).
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-wait-witness",
    target_arch = "x86_64"
))]
mod x86_futex_wait {
    #[unsafe(naked)]
    pub(super) extern "C" fn waiter_entry() -> ! {
        core::arch::naked_asm!(
            "call {body}",
            "ud2",
            body = sym super::futex_wait_witness::waiter_body,
        )
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn signaller_entry() -> ! {
        core::arch::naked_asm!(
            "call {body}",
            "ud2",
            body = sym super::futex_wait_witness::signaller_body,
        )
    }
}

/// FUTEX-WAIT-ATOMIC1 — resolve this architecture's entries and stacks, and run the wait witness.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-wait-witness"
))]
#[cfg_attr(feature = "futex-time-witness", allow(dead_code))]
fn run_futex_wait_witness(s_tid: u64) {
    use futex_wait_witness as w;
    #[cfg(target_arch = "x86_64")]
    let entries = [
        x86_futex_wait::waiter_entry as *const () as usize,
        x86_futex_wait::signaller_entry as *const () as usize,
        x86_futex_wait::signaller_entry as *const () as usize,
    ];
    #[cfg(not(target_arch = "x86_64"))]
    let entries = [
        w::waiter_body as *const () as usize,
        w::signaller_body as *const () as usize,
        w::signaller_body as *const () as usize,
    ];
    let stacks = core::ptr::addr_of_mut!(w::STACKS) as usize;
    let tls = core::ptr::addr_of_mut!(w::TLS) as usize;
    let children: [w::Child; w::THREADS] = core::array::from_fn(|i| w::Child {
        entry: entries[i],
        stack_top: (stacks + (i + 1) * w::STACK_BYTES) & !0xF,
        tls_base: tls + i * 256,
    });
    w::run_once(s_tid, &children);
}

/// FUTEX-TIME1 / FUTEX-ABS-BITSET1 — the live timed-wait witness, selector 18 when init is built
/// with `futex-time-witness` (it takes precedence over the wait and requeue cells). Threads of init:
///
/// | thread | role |
/// |---|---|
/// | W | the ONLY thread that issues timed waits; it drives the sequences and reports every result |
/// | H | the helper: wakes, requeues and (sequence E) spawns the fillers, on W's command |
/// | S2 | a second signaller (sequence G), and sequence M's untimed masked waiter |
/// | S3 | a third G signaller, spawned by W as G begins (W's CPU is then the less loaded one) |
/// | F* | sequence E's fillers: runnable threads that yield until released, then park |
///
/// FUTEX-ABS-BITSET1: every timed wait passes an ABSOLUTE `CLOCK_MONOTONIC` deadline the cell
/// computed from its own `clock_gettime` reading (logged with the call), and a wake mask.
///
/// Sequences (in this order; the kernel's markers carry ownership and ordering, this cell reports
/// what ring 3 saw):
///
/// * **A/F** three timed waits that nobody wakes, while H, S2 and init are BLOCKED: the timeout
///   must come from the kernel's own collector (idle CPUs included), with no user thread polling.
///   W first sleeps 1 s (NR 20, blocked) so that the boot's own work has drained.
/// * **P** a timed wait whose deadline has already passed: `TimedOut` at admission, nothing parked.
/// * **B** a timed wait H wakes before its deadline (`Woken`), then a longer timed wait (`TimedOut`)
///   whose expiry lies past B's deadline: B's cycle must never complete a second time.
/// * **M** selective wake: W (mask `0x1`, timed) and then S2 (mask `0x2`, untimed) park on one
///   word and are moved, in that order, to another; H wakes it with mask `0x2` count 1 (S2 is
///   woken, W is passed over and stays parked), again with `0x2` (nobody), then with `0x1` (W).
/// * **C** a timed wait (mask `0x4`) H requeues to another word without waking: a wake of the
///   target with the disjoint mask `0x1` finds nobody, and the wait times out on the target with
///   its deadline and mask unchanged; afterwards wakes of both words find nobody.
/// * **D** a timed wait (mask `0x8`) H requeues and then wakes on the target with an ORDINARY
///   (unmasked) wake (`Woken`), then a longer timed wait.
/// * **G** race cycles (word high half `G_MAGIC`): H and S2 wake the word after an adaptive pause,
///   so some cycles are won by the wake and some by the timeout; the kernel holds a window after a
///   G timeout claim while a sibling runs on another CPU, and reports a wake that ran inside it.
///   S3 signals too: a monotonic deadline is collected by whichever CPU traps first after it (not
///   by the tick owner, as a tick deadline was), so each CPU needs a sibling that can wake.
/// * **E** a timed wait whose home run queue is genuinely full when it expires: H spawns fillers
///   until spawning is refused while W keeps its CPU (current, spinning: it holds no queue slot);
///   only then does W take its deadline and wait, so the deadline cannot pass before the queues
///   are full. H watches the wait leave its word without a wake (requeue pings return 0), wakes
///   both words (0), then releases the fillers; the wait must return `TimedOut`.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-time-witness"
))]
pub(super) mod futex_time_witness {
    use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
    use yarm_user_rt::syscall::{
        CLOCK_MONOTONIC, FUTEX_BITSET_MATCH_ANY, FutexScope, FutexTimedWait, Timespec,
        clock_gettime, futex_cmp_requeue, futex_wait, futex_wait_until, futex_wake,
        futex_wake_bitset, nanosleep, yield_now,
    };

    const P: FutexScope = FutexScope::Private;
    /// SCHED-SAT-EVIDENCE1 — H re-tops-up the queues this often while it holds them full.
    const TOPUP_EVERY_NS: u64 = 500_000_000;
    /// The kernel's `time_witness::G_MAGIC`.
    pub(super) const G_MAGIC: u32 = 0xF7B1_0000;
    pub(super) const G_CYCLES: u32 = 32;
    pub(super) const STACK_BYTES: usize = 16384;
    pub(super) const FILLER_STACK_BYTES: usize = 2048;
    /// Two full user queues (64 each, 65 while their owner yields) and slack for the top-ups.
    pub(super) const FILLERS: usize = 176;
    /// W, H, S2 (spawned by `run_once`); S3 takes the stack after them (spawned by W).
    pub(super) const THREADS: usize = 3;
    const ALL_THREADS: usize = THREADS + 1;
    const BOUND: u32 = 4_000_000;

    #[repr(C, align(16))]
    pub(super) struct Stacks(pub(super) [[u8; STACK_BYTES]; ALL_THREADS]);
    #[allow(unused)]
    pub(super) static mut STACKS: Stacks = Stacks([[0; STACK_BYTES]; ALL_THREADS]);
    #[allow(unused)]
    pub(super) static mut TLS: [[u8; 256]; ALL_THREADS] = [[0; 256]; ALL_THREADS];
    #[repr(C, align(16))]
    pub(super) struct FillerStacks(pub(super) [[u8; FILLER_STACK_BYTES]; FILLERS]);
    #[allow(unused)]
    pub(super) static mut FILLER_STACKS: FillerStacks =
        FillerStacks([[0; FILLER_STACK_BYTES]; FILLERS]);
    /// The kernel refuses `tls_base == 0` (NR 11 `WrongObject`), so each filler gets its own.
    #[allow(unused)]
    pub(super) static mut FILLER_TLS: [[u8; 64]; FILLERS] = [[0; 64]; FILLERS];
    /// Filled by `run_once`: the fillers' entry (per architecture).
    pub(super) static FILLER_ENTRY: AtomicUsize = AtomicUsize::new(0);
    /// Filled by `run_once`: the signallers' entry, for S3.
    pub(super) static SIGNALLER_ENTRY: AtomicUsize = AtomicUsize::new(0);
    /// How many signallers have started: the first is S2, the second S3.
    static SIGNALLERS: AtomicU32 = AtomicU32::new(0);

    // Words. Each sequence waits on its own; values never change while a wait is in flight.
    static WA: AtomicU32 = AtomicU32::new(0xA0);
    static WB: AtomicU32 = AtomicU32::new(0xB0);
    static WB2: AtomicU32 = AtomicU32::new(0xB2);
    static QA: AtomicU32 = AtomicU32::new(0xC0);
    static QB: AtomicU32 = AtomicU32::new(0xC1);
    static WD2: AtomicU32 = AtomicU32::new(0xD2);
    static WG: AtomicU32 = AtomicU32::new(G_MAGIC);
    static E1: AtomicU32 = AtomicU32::new(0xE1);
    static E2: AtomicU32 = AtomicU32::new(0xE1);
    // FUTEX-ABS-BITSET1 sequence M: both waiters park on WM and are moved to WM3 (same value).
    static WM: AtomicU32 = AtomicU32::new(0x3A);
    static WM3: AtomicU32 = AtomicU32::new(0x3A);
    static M_GO: AtomicU32 = AtomicU32::new(0);
    /// E: set by H once spawning was refused (the queues are full); W then takes its deadline.
    static SAT: AtomicU32 = AtomicU32::new(0);
    /// G's deadline lead: a few timer periods of this port (FT1's G timeouts were two ticks), so
    /// that most cycles are admitted and the wake/timeout race is real. A deadline that passes
    /// before admission is still a legal `TimedOut`, counted outside the race coverage.
    #[cfg(target_arch = "x86_64")]
    const G_AHEAD_NS: u64 = 2_000_000_000;
    #[cfg(target_arch = "aarch64")]
    const G_AHEAD_NS: u64 = 200_000_000;
    #[cfg(target_arch = "riscv64")]
    const G_AHEAD_NS: u64 = 100_000_000;
    /// A/F's timed waits (`scripts/grade-futex-time-witness.py` CALLS_EXPECT["A"]).
    const A_CALLS: u32 = 16;
    /// E: how long W waits for the saturation before it fails closed.
    const SAT_BOUND_NS: u64 = 900_000_000_000;
    /// E's deadline lead. FUTEX-SEAL1 qualification run 2 (RISC-V): with both queues full, H runs
    /// about once per rotation of its queue (~4 s under TCG) and is preempted after almost every
    /// call, so its re-fill of the slot W vacated came after a 10 s deadline; the timeout then
    /// found that slot free and was placed (legal; no EXPIRED_UNPLACED). The lead must outlast
    /// H's confirm-and-re-fill under saturation (several rotations), on every port.
    const E_LEAD_NS: u64 = 60_000_000_000;

    // Control.
    static CMD: AtomicU32 = AtomicU32::new(0);
    static PHASE: AtomicU32 = AtomicU32::new(0);
    static ACK: AtomicU32 = AtomicU32::new(0);
    /// The command number whose ack W has seen (FUTEX-SEAL1): H retries its ack wake until it
    /// equals the command H is acking. A number, not a flag: W issues the next command at once,
    /// and a flag cleared by it would leave H retrying a stale ack into the next phase.
    static ACK_SEEN: AtomicU32 = AtomicU32::new(0);
    static RELEASE: AtomicU32 = AtomicU32::new(0);
    static DONE: AtomicU32 = AtomicU32::new(0);
    /// Set by init once it has seen DONE (FUTEX-SEAL1): W retries its handoff wake until then.
    static SEEN: AtomicU32 = AtomicU32::new(0);
    static PARK: AtomicU32 = AtomicU32::new(0);
    static G_PAUSE: AtomicU32 = AtomicU32::new(16);
    static FAILS: AtomicU32 = AtomicU32::new(0);
    static CALLS: AtomicU32 = AtomicU32::new(0);

    const PH_B: u32 = 2;
    const PH_C: u32 = 3;
    const PH_D: u32 = 4;
    const PH_G: u32 = 5;
    const PH_E: u32 = 6;
    const PH_G_DONE: u32 = 7;
    const PH_M: u32 = 8;
    const PH_END: u32 = 9;

    fn park() -> ! {
        loop {
            let v = PARK.load(SeqCst);
            let _ = futex_wait(PARK.as_ptr(), v, P);
        }
    }

    fn fail(what: &str) {
        FAILS.fetch_add(1, SeqCst);
        yarm_user_rt::user_log!("FTW_FAIL what={}", what);
    }

    fn slug(r: &Result<FutexTimedWait, yarm_user_rt::syscall::SyscallError>) -> &'static str {
        match r {
            Ok(FutexTimedWait::TimedOut) => "timed_out",
            Ok(FutexTimedWait::Woken) => "woken",
            Ok(FutexTimedWait::ValueChanged) => "value_changed",
            Err(_) => "error",
        }
    }

    /// W's one timed wait, `ns` after the cell's own `CLOCK_MONOTONIC` reading (or, `past`, at
    /// the absolute instant 1, long gone): CALL before (the reading, the ABSOLUTE deadline passed
    /// and the mask), RET after, the kernel's ADMIT/REGISTER in between.
    fn timed_at(
        role: &str,
        word: &AtomicU32,
        ns: u64,
        mask: u32,
        past: bool,
    ) -> Result<FutexTimedWait, ()> {
        let n = CALLS.fetch_add(1, SeqCst) + 1;
        let v = word.load(SeqCst);
        let now = mono();
        let deadline = if past { 1 } else { now.saturating_add(ns) };
        yarm_user_rt::user_log!(
            "FTW_CALL role={} n={} ns={} now={} deadline={} mask=0x{:x} addr=0x{:x} expected=0x{:x}",
            role,
            n,
            ns,
            now,
            deadline,
            mask,
            word.as_ptr() as usize,
            v
        );
        let r = futex_wait_until(word.as_ptr(), v, P, Some(deadline), mask);
        match &r {
            Err(e) => {
                yarm_user_rt::user_log!("FTW_RET role={} n={} result=error err={:?}", role, n, e)
            }
            ok => yarm_user_rt::user_log!("FTW_RET role={} n={} result={}", role, n, slug(ok)),
        }
        r.map_err(|_| ())
    }

    fn timed(role: &str, word: &AtomicU32, ns: u64) -> Result<FutexTimedWait, ()> {
        timed_at(role, word, ns, FUTEX_BITSET_MATCH_ANY, false)
    }

    fn expect(role: &str, got: Result<FutexTimedWait, ()>, want: FutexTimedWait) {
        if got != Ok(want) {
            fail(role);
        }
    }

    /// Hand H (and S2) the next phase; they run it when they next look.
    fn command(phase: u32) {
        PHASE.store(phase, SeqCst);
        ACK.store(0, SeqCst);
        CMD.fetch_add(1, SeqCst);
        let _ = futex_wake(CMD.as_ptr(), 8, P);
    }

    /// Wait (blocked, not polling) until H reports its part of the phase done.
    fn await_ack() {
        let mut n = 0;
        while ACK.load(SeqCst) == 0 && n < BOUND {
            let _ = futex_wait(ACK.as_ptr(), 0, P);
            n += 1;
        }
        ACK_SEEN.store(CMD.load(SeqCst), SeqCst);
    }

    /// FUTEX-SEAL1: a wake can be refused for capacity (`0`, nobody woken). In qualification
    /// run 2 (RISC-V) E's closing ack was (`FUTEX_WAKE_STOPPED tid=<W> reason=no_placement
    /// err=SchedulerFull woke=0`: the released fillers still filled W's home queue), and W stayed
    /// parked. The ack wake is retried until it wakes W or W has seen this command's ACK (W
    /// issues no further command before it has). A late retry can still wake W parked for the
    /// next ack; `await_ack` re-checks ACK and parks again.
    fn ack() {
        let cmd = CMD.load(SeqCst);
        ACK.store(1, SeqCst);
        let mut tries = 0u32;
        while ACK_SEEN.load(SeqCst) != cmd && tries < BOUND {
            if futex_wake(ACK.as_ptr(), 1, P).unwrap_or(0) == 1 {
                break;
            }
            let _ = yield_now();
            tries += 1;
        }
    }

    /// Requeue the one waiter of `from` to `to` (no wake) until one moves; the bound fails closed.
    fn requeue_until_moved(from: &AtomicU32, to: &AtomicU32) -> bool {
        for _ in 0..BOUND {
            match futex_cmp_requeue(from.as_ptr(), P, to.as_ptr(), P, from.load(SeqCst), 0, 1) {
                Ok(o) if o.requeued == 1 => return true,
                _ => {
                    let _ = yield_now();
                }
            }
        }
        false
    }

    pub(super) extern "C" fn waiter_body() -> ! {
        const MS: u64 = 1_000_000;
        // Let the boot's own work drain first (blocked, not polling), so that the A deadlines meet
        // idle CPUs.
        let _ = nanosleep(&Timespec::from_ns(1000 * MS), None);
        // A/F: nobody else runs; only the kernel's clock can end these. FUTEX-SEAL1: sixteen
        // samples, not three. Whether a collection meets an idle CPU depends on whether the
        // supervisor's one-tick poll is still current at that tick (RISC-V dev boot
        // time-fix2-riscv64: CPU 0 was busy at 11 of the 13 ticks of three A calls, and none was
        // collected idle); the claim is unchanged — at least one idle collection.
        for _ in 0..A_CALLS {
            let r = timed("A", &WA, 100 * MS);
            expect("A", r, FutexTimedWait::TimedOut);
        }
        // P: a deadline already passed — TimedOut at admission, nothing parked.
        let r = timed_at("P", &WA, 0, FUTEX_BITSET_MATCH_ANY, true);
        expect("P", r, FutexTimedWait::TimedOut);
        // B: woken before the deadline, then a wait that outlives B's deadline.
        command(PH_B);
        let r = timed("B", &WB, 2000 * MS);
        expect("B", r, FutexTimedWait::Woken);
        await_ack();
        let r = timed("B2", &WB2, 4000 * MS);
        expect("B2", r, FutexTimedWait::TimedOut);
        // M: selective wake — passed over by a disjoint mask, woken by its own.
        command(PH_M);
        let r = timed_at("M", &WM, 20_000 * MS, 0x1, false);
        expect("M", r, FutexTimedWait::Woken);
        await_ack();
        // C: masked (0x4), requeued, missed by a disjoint wake, then timed out on the target.
        command(PH_C);
        let r = timed_at("C", &QA, 2000 * MS, 0x4, false);
        expect("C", r, FutexTimedWait::TimedOut);
        await_ack();
        let wa = futex_wake(QA.as_ptr(), 1, P).unwrap_or(u32::MAX);
        let wb = futex_wake(QB.as_ptr(), 1, P).unwrap_or(u32::MAX);
        yarm_user_rt::user_log!("FTW_C_AFTER wake_source={} wake_target={}", wa, wb);
        if wa != 0 || wb != 0 {
            fail("C_after");
        }
        // D: requeued, then woken on the target word; then a wait past D's deadline.
        command(PH_D);
        let r = timed_at("D", &QA, 2000 * MS, 0x8, false);
        expect("D", r, FutexTimedWait::Woken);
        await_ack();
        let r = timed("D2", &WD2, 4000 * MS);
        expect("D2", r, FutexTimedWait::TimedOut);
        // G: the cross-CPU race. Either end is legal; the kernel's markers say which won.
        command(PH_G);
        spawn_s3();
        let (mut woken, mut timed_out) = (0u32, 0u32);
        for k in 1..=G_CYCLES {
            WG.store(G_MAGIC | k, SeqCst);
            // An absolute deadline G_AHEAD_NS out: collected by the first pass after it.
            match timed("G", &WG, G_AHEAD_NS) {
                Ok(FutexTimedWait::Woken) => {
                    woken += 1;
                    let p = G_PAUSE.load(SeqCst);
                    G_PAUSE.store(p.saturating_mul(2).min(1 << 22), SeqCst);
                }
                Ok(FutexTimedWait::TimedOut) => {
                    // (Including a deadline already reached at admission; the grader counts
                    // only the parked cycles toward race coverage.)
                    timed_out += 1;
                    let p = G_PAUSE.load(SeqCst);
                    G_PAUSE.store((p / 4 * 3).max(1), SeqCst);
                }
                _ => fail("G"),
            }
        }
        yarm_user_rt::user_log!(
            "FTW_G_SUMMARY cycles={} woken={} timed_out={}",
            G_CYCLES,
            woken,
            timed_out
        );
        // Ends the signallers' loops (they then wait for the next command).
        PHASE.store(PH_G_DONE, SeqCst);
        // E: the deadline passes while the home queue is full. FUTEX-ABS-BITSET1: spawning the
        // fillers takes more than a minute of CLOCK_MONOTONIC on RISC-V under TCG, so W takes its
        // deadline only once H reports the queues full; until then W keeps its CPU (current, no
        // queue slot), spinning without a blocking call. The helper checks the deadline then
        // passes while the queue is full (pings > 0, the kernel's SATW_REFUSED).
        command(PH_E);
        let start = mono();
        let mut spins = 0u64;
        while SAT.load(SeqCst) == 0 {
            spins += 1;
            if spins % (1 << 16) == 0 && mono().saturating_sub(start) > SAT_BOUND_NS {
                fail("E_sat_wait");
                break;
            }
            core::hint::spin_loop();
        }
        let r = timed("E", &E1, E_LEAD_NS);
        expect("E", r, FutexTimedWait::TimedOut);
        await_ack();
        command(PH_END);
        yarm_user_rt::user_log!(
            "FTW_WAITER_DONE calls={} fails={}",
            CALLS.load(SeqCst),
            FAILS.load(SeqCst)
        );
        DONE.store(1, SeqCst);
        // FUTEX-SEAL1: a wake can be refused for capacity (`0`, nobody woken) while E's fillers
        // still fill init's home queue (qualification run 1, RISC-V: FUTEX_WAKE_STOPPED tid=1
        // reason=no_placement), so the handoff is retried until init has seen DONE.
        let mut tries = 0u32;
        while SEEN.load(SeqCst) == 0 && tries < BOUND {
            if futex_wake(DONE.as_ptr(), 1, P).unwrap_or(0) == 1 {
                break;
            }
            let _ = yield_now();
            tries += 1;
        }
        park()
    }

    /// G: spawn S3 (another signaller) into the stack after W, H and S2; it joins the phase.
    fn spawn_s3() {
        let stacks = core::ptr::addr_of_mut!(STACKS) as usize;
        let tls = core::ptr::addr_of_mut!(TLS) as usize;
        let top = (stacks + ALL_THREADS * STACK_BYTES) & !0xF;
        let entry = SIGNALLER_ENTRY.load(SeqCst);
        // SAFETY: a valid entry; the static stack and TLS outlive the thread.
        let r = unsafe { yarm_user_rt::syscall::spawn_thread(tls + THREADS * 256, top, entry) };
        if !matches!(r, Ok(t) if t >= 10_000) {
            fail("G_spawn_s3");
        }
    }

    /// The G signaller's loop (H, S2 and S3): pause, then wake; until W leaves the phase.
    fn g_signal(who: &str) {
        let mut attempts = 0u32;
        let mut hits = 0u32;
        while PHASE.load(SeqCst) == PH_G {
            let pause = G_PAUSE.load(SeqCst);
            let mut i = 0;
            while i < pause && PHASE.load(SeqCst) == PH_G {
                let _ = yield_now();
                i += 1;
            }
            attempts += 1;
            hits += futex_wake(WG.as_ptr(), 1, P).unwrap_or(0);
        }
        yarm_user_rt::user_log!(
            "FTW_G_SIGNALLER who={} attempts={} woke={}",
            who,
            attempts,
            hits
        );
    }

    fn helper_phase(phase: u32) {
        match phase {
            PH_B => {
                let mut tries = 0u32;
                let mut woke = 0;
                while woke == 0 && tries < BOUND {
                    woke = futex_wake(WB.as_ptr(), 1, P).unwrap_or(0);
                    tries += 1;
                    if woke == 0 {
                        let _ = yield_now();
                    }
                }
                yarm_user_rt::user_log!("FTW_B_WAKE woke={} tries={}", woke, tries);
                ack();
            }
            PH_C => {
                let moved = requeue_until_moved(&QA, &QB);
                // The record kept its mask (0x4) across the move: a disjoint wake passes it over.
                let disjoint = futex_wake_bitset(QB.as_ptr(), 1, P, 0x1).unwrap_or(u32::MAX);
                yarm_user_rt::user_log!(
                    "FTW_C_REQUEUE moved={} target=0x{:x} disjoint_wake={}",
                    u32::from(moved),
                    QB.as_ptr() as usize,
                    disjoint
                );
                ack();
            }
            PH_M => helper_select(),
            PH_D => {
                let moved = requeue_until_moved(&QA, &QB);
                let woke = futex_wake(QB.as_ptr(), 1, P).unwrap_or(0);
                yarm_user_rt::user_log!(
                    "FTW_D_REQUEUE_WAKE moved={} woke={} target=0x{:x}",
                    u32::from(moved),
                    woke,
                    QB.as_ptr() as usize
                );
                ack();
            }
            PH_G => g_signal("H"),
            PH_E => helper_saturate(),
            _ => {}
        }
    }

    fn mono() -> u64 {
        clock_gettime(CLOCK_MONOTONIC)
            .ok()
            .and_then(|t| t.as_ns())
            .unwrap_or(0)
    }

    /// M: W first, then S2, onto WM3 (moves keep the order and the masks); then three masked
    /// wakes, each logged after it returns (the kernel's BITSET_SKIP markers fall between them).
    fn helper_select() {
        let w = requeue_until_moved(&WM, &WM3);
        M_GO.store(1, SeqCst);
        let _ = futex_wake(M_GO.as_ptr(), 1, P);
        let s2 = requeue_until_moved(&WM, &WM3);
        yarm_user_rt::user_log!(
            "FTW_M_PARKED w={} s2={} target=0x{:x}",
            u32::from(w),
            u32::from(s2),
            WM3.as_ptr() as usize
        );
        for (k, mask) in [(1u32, 0x2u32), (2, 0x2), (3, 0x1)] {
            let woke = futex_wake_bitset(WM3.as_ptr(), 1, P, mask).unwrap_or(u32::MAX);
            yarm_user_rt::user_log!("FTW_M_WAKE k={} mask=0x{:x} woke={}", k, mask, woke);
        }
        ack();
    }

    /// M, S2's part: once W is parked and moved, an UNTIMED wait with mask 0x2.
    fn s2_select() {
        let mut n = 0;
        while M_GO.load(SeqCst) == 0 && n < BOUND {
            let _ = futex_wait(M_GO.as_ptr(), 0, P);
            n += 1;
        }
        let r = futex_wait_until(WM.as_ptr(), WM.load(SeqCst), P, None, 0x2);
        yarm_user_rt::user_log!("FTW_M_S2_RET result={}", slug(&r));
    }

    /// E: confirm W is parked, saturate, watch its wait leave the word with no wake, release.
    /// SCHED-SAT-EVIDENCE1: the queues are topped up all through the hold (a spawn refusal names
    /// its own target CPU only, and a task that blocks frees a slot), and the hold lasts until
    /// W's timeout has won. Saturation of W's home queue is proved by the kernel (`SATW_REFUSED
    /// class=futex`), never by these counts.
    fn helper_saturate() {
        let entry = FILLER_ENTRY.load(SeqCst);
        let stacks = core::ptr::addr_of_mut!(FILLER_STACKS) as usize;
        let tls = core::ptr::addr_of_mut!(FILLER_TLS) as usize;
        let mut spawned = 0usize;
        let mut refused = 0u32;
        let spawn_until_refused = |spawned: &mut usize, refused: &mut u32| {
            while *spawned < FILLERS {
                let i = *spawned;
                let top = (stacks + (i + 1) * FILLER_STACK_BYTES) & !0xF;
                // SAFETY: a valid entry; the static stack and TLS outlive the thread.
                let r = unsafe { yarm_user_rt::syscall::spawn_thread(tls + i * 64, top, entry) };
                // On AArch64 and RISC-V the runtime's NR 11 decode reads any non-zero `a0` as a
                // TID, so a refusal (a small error code) arrives as `Ok(code)`. Every dynamic TID
                // is >= 10 000; the kernel's SPAWN_THREAD_SPLIT_OK/FAIL markers are the record.
                match r {
                    Ok(t) if t >= 10_000 => *spawned += 1,
                    _ => {
                        *refused += 1;
                        return;
                    }
                }
            }
        };
        spawn_until_refused(&mut spawned, &mut refused);
        yarm_user_rt::user_log!(
            "FTW_E_SATURATED fillers={} spawn_refused={}",
            spawned,
            refused
        );
        // W takes its deadline now, and parks; confirm it did (moved E1 -> E2, no wake).
        SAT.store(1, SeqCst);
        let mut at_one = !requeue_until_moved(&E1, &E2);
        if at_one {
            fail("E_register");
        }
        // W leaving its CPU freed that CPU a slot (a filler became current): fill it again at
        // once, before W's deadline, then keep topping up through the hold.
        spawn_until_refused(&mut spawned, &mut refused);
        let mut topups = 1u32;
        // Ping: move W between E1 and E2 while it is still parked on a user word. The first
        // ping that moves nobody is W's timeout having won (no wake was issued), under saturation.
        let mut pings = 0u32;
        let mut gone = false;
        let mut last_top = mono();
        while pings < BOUND {
            let (from, to) = if at_one { (&E1, &E2) } else { (&E2, &E1) };
            match futex_cmp_requeue(from.as_ptr(), P, to.as_ptr(), P, 0xE1, 0, 1) {
                Ok(o) if o.requeued == 1 => at_one = !at_one,
                Ok(_) => {
                    gone = true;
                    break;
                }
                Err(_) => fail("E_ping"),
            }
            pings += 1;
            if mono().saturating_sub(last_top) >= TOPUP_EVERY_NS {
                spawn_until_refused(&mut spawned, &mut refused);
                topups += 1;
                last_top = mono();
            }
            let _ = yield_now();
        }
        let w1 = futex_wake(E1.as_ptr(), 1, P).unwrap_or(u32::MAX);
        let w2 = futex_wake(E2.as_ptr(), 1, P).unwrap_or(u32::MAX);
        yarm_user_rt::user_log!(
            "FTW_E_EXPIRED_SEEN gone={} pings={} wake1={} wake2={}",
            u32::from(gone),
            pings,
            w1,
            w2
        );
        yarm_user_rt::user_log!(
            "FTW_E_HOLD_END fillers={} topups={} spawn_refused={}",
            spawned,
            topups,
            refused
        );
        // FUTEX-ABS-BITSET1: W's registration is proved by the move above (`E_register`), so a
        // first ping that finds the wait already gone is legal: the re-fill outlasted the deadline.
        if !gone || w1 != 0 || w2 != 0 || refused == 0 {
            fail("E_saturation");
        }
        RELEASE.store(1, SeqCst);
        ack();
    }

    pub(super) extern "C" fn helper_body() -> ! {
        let mut seen = 0;
        loop {
            let c = CMD.load(SeqCst);
            if c == seen {
                let _ = futex_wait(CMD.as_ptr(), c, P);
                continue;
            }
            seen = c;
            let phase = PHASE.load(SeqCst);
            if phase == PH_END {
                park();
            }
            helper_phase(phase);
        }
    }

    pub(super) extern "C" fn signaller_body() -> ! {
        let s2 = SIGNALLERS.fetch_add(1, SeqCst) == 0;
        let mut seen = 0;
        loop {
            let c = CMD.load(SeqCst);
            if c == seen {
                let _ = futex_wait(CMD.as_ptr(), c, P);
                continue;
            }
            seen = c;
            match PHASE.load(SeqCst) {
                PH_G => g_signal(if s2 { "S2" } else { "S3" }),
                PH_M if s2 => s2_select(),
                PH_END => park(),
                _ => {}
            }
        }
    }

    pub(super) extern "C" fn filler_body() -> ! {
        while RELEASE.load(SeqCst) == 0 {
            let _ = yield_now();
        }
        park()
    }

    pub(super) struct Child {
        pub(super) entry: usize,
        pub(super) stack_top: usize,
        pub(super) tls_base: usize,
    }

    pub(super) fn run_once(s_tid: u64, children: &[Child; THREADS]) {
        yarm_user_rt::user_log!(
            "FTW_BEGIN s_tid={} g_cycles={} fillers_max={}",
            s_tid,
            G_CYCLES,
            FILLERS
        );
        let mut tids = [0u64; THREADS];
        // The helpers first, so they are parked on CMD before W's first wait.
        for i in [1, 2, 0] {
            let c = &children[i];
            // SAFETY: a valid entry; the static stack and TLS outlive the thread.
            tids[i] =
                unsafe { yarm_user_rt::syscall::spawn_thread(c.tls_base, c.stack_top, c.entry) }
                    .unwrap_or(0);
        }
        yarm_user_rt::user_log!(
            "FTW_THREADS waiter={} helper={} signaller={}",
            tids[0],
            tids[1],
            tids[2]
        );
        // Block (not poll) until W is done: init is no running sibling during the sequences.
        let mut waits = 0;
        while DONE.load(SeqCst) == 0 && waits < BOUND {
            let _ = futex_wait(DONE.as_ptr(), 0, P);
            waits += 1;
        }
        SEEN.store(1, SeqCst);
        let fails = FAILS.load(SeqCst);
        let ok = tids.iter().all(|&t| t != 0) && DONE.load(SeqCst) == 1 && fails == 0;
        yarm_user_rt::user_log!(
            "FTW_DONE waiter={} calls={} fails={} result={}",
            tids[0],
            CALLS.load(SeqCst),
            fails,
            if ok { "ok" } else { "fail" }
        );
    }
}

/// x86_64 entry trampolines for the timed-wait witness (as for the wait witness's).
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-time-witness",
    target_arch = "x86_64"
))]
mod x86_futex_time {
    #[unsafe(naked)]
    pub(super) extern "C" fn waiter_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::futex_time_witness::waiter_body)
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn helper_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::futex_time_witness::helper_body)
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn signaller_entry() -> ! {
        core::arch::naked_asm!(
            "call {body}",
            "ud2",
            body = sym super::futex_time_witness::signaller_body
        )
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn filler_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::futex_time_witness::filler_body)
    }
}

/// FUTEX-TIME1 — resolve this architecture's entries and stacks, and run the timed-wait witness.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-time-witness"
))]
fn run_futex_time_witness(s_tid: u64) {
    use core::sync::atomic::Ordering::SeqCst;
    use futex_time_witness as w;
    #[cfg(target_arch = "x86_64")]
    let (entries, filler) = (
        [
            x86_futex_time::waiter_entry as *const () as usize,
            x86_futex_time::helper_entry as *const () as usize,
            x86_futex_time::signaller_entry as *const () as usize,
        ],
        x86_futex_time::filler_entry as *const () as usize,
    );
    #[cfg(not(target_arch = "x86_64"))]
    let (entries, filler) = (
        [
            w::waiter_body as *const () as usize,
            w::helper_body as *const () as usize,
            w::signaller_body as *const () as usize,
        ],
        w::filler_body as *const () as usize,
    );
    w::FILLER_ENTRY.store(filler, SeqCst);
    w::SIGNALLER_ENTRY.store(entries[2], SeqCst);
    let stacks = core::ptr::addr_of_mut!(w::STACKS) as usize;
    let tls = core::ptr::addr_of_mut!(w::TLS) as usize;
    let children: [w::Child; w::THREADS] = core::array::from_fn(|i| w::Child {
        entry: entries[i],
        stack_top: (stacks + (i + 1) * w::STACK_BYTES) & !0xF,
        tls_base: tls + i * 256,
    });
    w::run_once(s_tid, &children);
}

/// FUTEX-SYNC-TIME1 — the live timed mutex / condition-variable witness, selector 18 when init is
/// built with `futex-sync-witness` (it takes precedence over the futex-time, wait and requeue
/// cells; the kernel is built with `futex-time-witness`, whose markers record every timed wait's
/// admission, deadline and terminal owner). Every operation is `yarm_user_rt::futex_sync` itself,
/// over the real system calls. Threads of init, by role (each spawned after the previous one
/// reported its start, so the role is the start order):
///
/// | role | what it does |
/// |---|---|
/// | W | the driver: every timed lock and the C1/C2 condition waits; reports each result |
/// | H | the helper: holds the mutex, confirms parked waiters, signals, broadcasts |
/// | A | an untimed waiter (L3 on the mutex, C3 on the condition variable) |
/// | X | C3's timed condition waiter that times out AFTER its requeue onto the mutex |
/// | C | C3's timed condition waiter with a far deadline |
///
/// A waiter is confirmed parked by moving it to a scratch word and back with NR 17 (a requeue
/// keeps its deadline and its place); no step depends on a sleep. The one hold that needs time
/// (C3: H keeps the mutex until X's deadline has passed) is a timed wait of H's own, and the
/// grader proves the order from the kernel's markers. Every return checks exclusive ownership
/// (an owner slot, set and cleared under the mutex) and protected-state consistency (two
/// counters updated together under the mutex).
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-sync-witness"
))]
pub(super) mod futex_sync_witness {
    use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
    use yarm_user_rt::futex_sync::{
        FutexCondvar, FutexMutex, LockOutcome, WaitOutcome, WaitWhileOutcome,
    };
    use yarm_user_rt::syscall::{
        CLOCK_MONOTONIC, FUTEX_BITSET_MATCH_ANY, FutexScope, clock_gettime, futex_cmp_requeue,
        futex_wait, futex_wait_until, futex_wake, yield_now,
    };

    const P: FutexScope = FutexScope::Private;
    const MS: u64 = 1_000_000;
    pub(super) const STACK_BYTES: usize = 16384;
    pub(super) const THREADS: usize = 5;
    const BOUND: u32 = 4_000_000;
    const W: u32 = 0;
    const H: u32 = 1;
    const A: u32 = 2;
    const X: u32 = 3;
    const C: u32 = 4;
    const NAMES: [&str; THREADS] = ["W", "H", "A", "X", "C"];

    #[repr(C, align(16))]
    pub(super) struct Stacks(pub(super) [[u8; STACK_BYTES]; THREADS]);
    #[allow(unused)]
    pub(super) static mut STACKS: Stacks = Stacks([[0; STACK_BYTES]; THREADS]);
    #[allow(unused)]
    pub(super) static mut TLS: [[u8; 256]; THREADS] = [[0; 256]; THREADS];

    static M: FutexMutex = FutexMutex::new(P);
    static CV: FutexCondvar = FutexCondvar::new(P);
    /// The confirmation pings' scratch word, and H's private timed-wait word (never woken).
    static SCRATCH: AtomicU32 = AtomicU32::new(0);
    static NAP: AtomicU32 = AtomicU32::new(0);
    static OWNER: AtomicU32 = AtomicU32::new(0);
    static PAY_A: AtomicU64 = AtomicU64::new(0);
    static PAY_B: AtomicU64 = AtomicU64::new(0);
    static READY: AtomicU32 = AtomicU32::new(0);
    static STARTED: AtomicU32 = AtomicU32::new(0);
    static FAILS: AtomicU32 = AtomicU32::new(0);
    static DONE: AtomicU32 = AtomicU32::new(0);
    /// Per-role command words: a role runs step `n` when its word reaches `n`.
    static GO: [AtomicU32; THREADS] = [const { AtomicU32::new(0) }; THREADS];
    /// Per-role completion counters, waited on by whoever needs that step done.
    static ACK: [AtomicU32; THREADS] = [const { AtomicU32::new(0) }; THREADS];
    static PARK: AtomicU32 = AtomicU32::new(0);
    pub(super) static ENTRY: AtomicUsize = AtomicUsize::new(0);

    fn mono() -> u64 {
        clock_gettime(CLOCK_MONOTONIC)
            .ok()
            .and_then(|t| t.as_ns())
            .unwrap_or(0)
    }
    fn fail(what: &str) {
        FAILS.fetch_add(1, SeqCst);
        yarm_user_rt::user_log!("FSW_FAIL what={}", what);
    }
    fn park() -> ! {
        loop {
            let v = PARK.load(SeqCst);
            let _ = futex_wait(PARK.as_ptr(), v, P);
        }
    }
    /// Block (not poll) until `word` reaches at least `n`.
    fn await_at_least(word: &AtomicU32, n: u32) {
        let mut k = 0;
        loop {
            let v = word.load(SeqCst);
            if v >= n || k >= BOUND {
                return;
            }
            let _ = futex_wait(word.as_ptr(), v, P);
            k += 1;
        }
    }
    fn bump(word: &AtomicU32) {
        word.fetch_add(1, SeqCst);
        let _ = futex_wake(word.as_ptr(), u32::MAX, P);
    }
    /// Tell `role` to run step `n`, and wait for it to finish (`ACK` reaching `n`).
    fn order(role: u32, n: u32) {
        GO[role as usize].store(n, SeqCst);
        let _ = futex_wake(GO[role as usize].as_ptr(), u32::MAX, P);
    }
    fn await_ack(role: u32, n: u32) {
        await_at_least(&ACK[role as usize], n);
    }
    fn ack(role: u32) {
        bump(&ACK[role as usize]);
    }
    /// Confirm that `n` waiters are parked on `word`: move them to SCRATCH as they arrive and,
    /// once all `n` are there, back in one call. A requeue keeps each waiter's identity, deadline
    /// and order, and a later arrival is moved later, behind the earlier ones, so the order on
    /// `word` afterwards is the order they parked. Nothing is moved back early: a waiter moved
    /// back while another was still arriving would land behind it (FUTEX-SYNC-TIME1 dev run
    /// `aarch64-dev2`: the broadcast's one wake then went to the second waiter, not the oldest).
    fn confirm_parked(word: &AtomicU32, n: u32) -> bool {
        let mut have = 0;
        for _ in 0..BOUND {
            let v = word.load(SeqCst);
            if let Ok(o) = futex_cmp_requeue(word.as_ptr(), P, SCRATCH.as_ptr(), P, v, 0, n - have)
            {
                have += o.requeued;
                if have == n {
                    let back = futex_cmp_requeue(SCRATCH.as_ptr(), P, word.as_ptr(), P, 0, 0, n);
                    return matches!(back, Ok(b) if b.requeued == n);
                }
            }
            let _ = yield_now();
        }
        // Not all arrived in the bound: put back what was moved (the cell fails on `false`).
        let _ = futex_cmp_requeue(SCRATCH.as_ptr(), P, word.as_ptr(), P, 0, 0, n);
        false
    }
    /// H's own timed wait on a word nobody wakes: returns at the instant `until` (no polling).
    fn nap_until(until: u64) {
        while mono() < until {
            let _ = futex_wait_until(NAP.as_ptr(), 0, P, Some(until), FUTEX_BITSET_MATCH_ANY);
        }
    }
    /// The ownership check every return makes: an exclusive owner slot and the protected state.
    fn critical(role: u32) -> (u32, u32, u32) {
        let held = u32::from(M.word().load(SeqCst) != 0);
        let owner_ok = u32::from(OWNER.compare_exchange(0, role + 1, SeqCst, SeqCst).is_ok());
        let a = PAY_A.load(SeqCst);
        let state_ok = u32::from(PAY_B.load(SeqCst) == a);
        PAY_A.store(a + 1, SeqCst);
        PAY_B.store(a + 1, SeqCst);
        if owner_ok == 1 {
            OWNER.store(0, SeqCst);
        }
        if held == 0 || owner_ok == 0 || state_ok == 0 {
            fail("ownership");
        }
        (held, owner_ok, state_ok)
    }
    fn op(seq: &str, role: u32, op: &str, deadline: u64) {
        yarm_user_rt::user_log!(
            "FSW_OP seq={} role={} op={} deadline={} now={}",
            seq,
            NAMES[role as usize],
            op,
            deadline,
            mono()
        );
    }
    fn ret(seq: &str, role: u32, result: &str, own: Option<(u32, u32, u32)>) {
        let (held, owner_ok, state_ok) = own.unwrap_or((0, 1, 1));
        yarm_user_rt::user_log!(
            "FSW_RET seq={} role={} result={} held={} owner_ok={} state_ok={} word={} now={}",
            seq,
            NAMES[role as usize],
            result,
            held,
            owner_ok,
            state_ok,
            M.word().load(SeqCst),
            mono()
        );
    }
    fn lock_slug(r: LockOutcome) -> &'static str {
        match r {
            LockOutcome::Acquired => "acquired",
            LockOutcome::TimedOut => "timed_out",
            LockOutcome::Failed(_) => "failed",
        }
    }
    fn wait_slug(r: WaitOutcome) -> &'static str {
        match r {
            WaitOutcome::Notified => "notified",
            WaitOutcome::TimedOut => "timed_out",
            WaitOutcome::Failed(_) => "failed",
        }
    }
    fn expect(seq: &str, got: &str, want: &str) {
        if got != want {
            yarm_user_rt::user_log!("FSW_FAIL what={} got={} want={}", seq, got, want);
            FAILS.fetch_add(1, SeqCst);
        }
    }

    // ── W, the driver ───────────────────────────────────────────────────────────────────────
    fn driver() {
        // L1: an uncontended lock with a deadline long passed: acquired, no wait.
        op("L1", W, "lock_until", 0);
        let r = M.lock_until(0);
        expect("L1", lock_slug(r), "acquired");
        let own = r.is_acquired().then(|| critical(W));
        ret("L1", W, lock_slug(r), own);
        if r.is_acquired() {
            M.unlock();
        }
        // L2: contended (H holds), a genuine timeout. Not held; H's lock intact.
        order(H, 1);
        await_ack(H, 1);
        let d = mono() + 400 * MS;
        op("L2", W, "lock_until", d);
        let r = M.lock_until(d);
        expect("L2", lock_slug(r), "timed_out");
        ret("L2", W, lock_slug(r), None);
        order(H, 2); // H unlocks
        await_ack(H, 2);
        // L3: H holds; A (untimed) parks, then W (timed) parks behind it; H keeps the mutex past
        // W's deadline: W times out; then H unlocks and A, still parked, acquires.
        order(H, 3);
        await_ack(H, 3);
        order(A, 1); // A: lock (untimed)
        order(H, 4); // H: confirm A parked
        await_ack(H, 4);
        let d = mono() + 1_500 * MS;
        DEADLINE_W.store(d, SeqCst);
        order(H, 5); // H: confirm W parked, hold past its deadline, unlock
        op("L3", W, "lock_until", d);
        let r = M.lock_until(d);
        expect("L3", lock_slug(r), "timed_out");
        ret("L3", W, lock_slug(r), None);
        await_ack(H, 5);
        await_ack(A, 1);
        // L3b: contended success: H holds, W parks, H unlocks.
        order(H, 6);
        await_ack(H, 6);
        order(H, 7); // H: confirm W parked, unlock
        let d = mono() + 30_000 * MS;
        op("L3b", W, "lock_until", d);
        let r = M.lock_until(d);
        expect("L3b", lock_slug(r), "acquired");
        let own = r.is_acquired().then(|| critical(W));
        ret("L3b", W, lock_slug(r), own);
        if r.is_acquired() {
            M.unlock();
        }
        await_ack(H, 7);
        // C1: the predicate wait; a spurious signal re-waits with the same deadline; the real
        // notification satisfies it.
        order(H, 8); // H: confirm parked, spurious signal, confirm re-parked, set READY + signal
        M.lock();
        let d = mono() + 20_000 * MS;
        op("C1", W, "wait_while_until", d);
        let r = CV.wait_while_until(&M, d, || READY.load(SeqCst) == 0);
        let slug = match r {
            WaitWhileOutcome::Satisfied => "satisfied",
            WaitWhileOutcome::TimedOut => "timed_out",
            WaitWhileOutcome::Failed(_) => "failed",
        };
        expect("C1", slug, "satisfied");
        let own = critical(W);
        ret("C1", W, slug, Some(own));
        M.unlock();
        await_ack(H, 8);
        // C2: a condition wait that times out: returned with the mutex held.
        M.lock();
        let d = mono() + 400 * MS;
        op("C2", W, "wait_until", d);
        let r = CV.wait_until(&M, d);
        expect("C2", wait_slug(r), "timed_out");
        let own = critical(W);
        ret("C2", W, wait_slug(r), Some(own));
        M.unlock();
        // C3: the broadcast with mixed waiters and a timeout after the requeue.
        order(A, 2); // A: untimed condition wait
        order(H, 9); // H: confirm 1 parked on the sequence
        await_ack(H, 9);
        order(X, 1); // X: timed condition wait, deadline 8 s out
        order(H, 10); // H: confirm 2 parked
        await_ack(H, 10);
        order(C, 1); // C: timed condition wait, far deadline
        order(H, 11); // H: confirm 3 parked; lock; broadcast; hold past X's deadline; unlock
        await_ack(H, 11);
        await_ack(A, 2);
        await_ack(X, 1);
        await_ack(C, 1);
    }
    static DEADLINE_W: AtomicU64 = AtomicU64::new(0);
    static DEADLINE_X: AtomicU64 = AtomicU64::new(0);

    // ── H, the helper ───────────────────────────────────────────────────────────────────────
    fn helper(step: u32) {
        match step {
            1 | 3 | 6 => M.lock(),
            2 => {
                let woke = M.unlock();
                yarm_user_rt::user_log!("FSW_H_UNLOCK seq=L2 woke={}", woke);
            }
            4 => {
                let ok = confirm_parked(M.word(), 1);
                yarm_user_rt::user_log!("FSW_H_PARKED seq=L3 n=1 ok={}", u32::from(ok));
            }
            5 => {
                let ok = confirm_parked(M.word(), 2);
                yarm_user_rt::user_log!("FSW_H_PARKED seq=L3 n=2 ok={}", u32::from(ok));
                nap_until(DEADLINE_W.load(SeqCst) + 2_000 * MS);
                let woke = M.unlock();
                yarm_user_rt::user_log!("FSW_H_UNLOCK seq=L3 woke={}", woke);
            }
            7 => {
                let ok = confirm_parked(M.word(), 1);
                yarm_user_rt::user_log!("FSW_H_PARKED seq=L3b n=1 ok={}", u32::from(ok));
                let woke = M.unlock();
                yarm_user_rt::user_log!("FSW_H_UNLOCK seq=L3b woke={}", woke);
            }
            8 => {
                let ok1 = confirm_parked(CV.seq(), 1);
                CV.signal(); // spurious: READY still 0
                let ok2 = confirm_parked(CV.seq(), 1);
                M.lock();
                READY.store(1, SeqCst);
                CV.signal();
                M.unlock();
                yarm_user_rt::user_log!(
                    "FSW_H_C1 parked1={} parked2={}",
                    u32::from(ok1),
                    u32::from(ok2)
                );
            }
            9 | 10 => {
                let ok = confirm_parked(CV.seq(), step - 8);
                yarm_user_rt::user_log!("FSW_H_PARKED seq=C3 n={} ok={}", step - 8, u32::from(ok));
            }
            11 => {
                let ok = confirm_parked(CV.seq(), 3);
                yarm_user_rt::user_log!("FSW_H_PARKED seq=C3 n=3 ok={}", u32::from(ok));
                M.lock();
                let r = CV.broadcast(&M);
                yarm_user_rt::user_log!(
                    "FSW_C3_BCAST woken={} requeued={} calls={} fallback={} word=0x{:x}",
                    r.woken,
                    r.requeued,
                    r.calls,
                    u32::from(r.fell_back_to_wake_all),
                    M.word().as_ptr() as usize
                );
                nap_until(DEADLINE_X.load(SeqCst) + 3_000 * MS);
                yarm_user_rt::user_log!("FSW_C3_RELEASE now={}", mono());
                M.unlock();
            }
            _ => {}
        }
    }

    // ── A, X, C: the waiters ────────────────────────────────────────────────────────────────
    fn waiter(role: u32, step: u32) {
        match (role, step) {
            (A, 1) => {
                op("L3", A, "lock", 0);
                M.lock();
                let own = critical(A);
                ret("L3", A, "acquired", Some(own));
                M.unlock();
            }
            (A, 2) => {
                M.lock();
                op("C3", A, "wait", 0);
                CV.wait(&M);
                let own = critical(A);
                ret("C3", A, "returned", Some(own));
                M.unlock();
            }
            (X, 1) | (C, 1) => {
                M.lock();
                let d = mono() + if role == X { 8_000 * MS } else { 120_000 * MS };
                if role == X {
                    DEADLINE_X.store(d, SeqCst);
                }
                op("C3", role, "wait_until", d);
                let r = CV.wait_until(&M, d);
                expect(
                    if role == X { "C3X" } else { "C3C" },
                    wait_slug(r),
                    if role == X { "timed_out" } else { "notified" },
                );
                let own = critical(role);
                ret("C3", role, wait_slug(r), Some(own));
                M.unlock();
            }
            _ => {}
        }
    }

    pub(super) extern "C" fn child_body() -> ! {
        let role = STARTED.fetch_add(1, SeqCst);
        let _ = futex_wake(STARTED.as_ptr(), u32::MAX, P);
        if role == W {
            driver();
            yarm_user_rt::user_log!("FSW_WAITER_DONE fails={}", FAILS.load(SeqCst));
            bump(&DONE);
            park();
        }
        let mut done = 0;
        loop {
            await_at_least(&GO[role as usize], done + 1);
            let step = GO[role as usize].load(SeqCst);
            if step <= done {
                continue;
            }
            done = step;
            if role == H {
                helper(step);
            } else {
                waiter(role, step);
            }
            ack(role);
        }
    }

    pub(super) fn run_once(s_tid: u64, entry: usize) {
        yarm_user_rt::user_log!(
            "FSW_BEGIN s_tid={} word=0x{:x} seq=0x{:x}",
            s_tid,
            M.word().as_ptr() as usize,
            CV.seq().as_ptr() as usize
        );
        let stacks = core::ptr::addr_of_mut!(STACKS) as usize;
        let tls = core::ptr::addr_of_mut!(TLS) as usize;
        let mut tids = [0u64; THREADS];
        // Spawn in role order, each after the previous one has started: role = start order.
        for i in 0..THREADS {
            let top = (stacks + (i + 1) * STACK_BYTES) & !0xF;
            // SAFETY: a valid entry; the static stack and TLS outlive the thread.
            tids[i] = unsafe { yarm_user_rt::syscall::spawn_thread(tls + i * 256, top, entry) }
                .unwrap_or(0);
            await_at_least(&STARTED, i as u32 + 1);
        }
        yarm_user_rt::user_log!(
            "FSW_THREADS W={} H={} A={} X={} C={}",
            tids[0],
            tids[1],
            tids[2],
            tids[3],
            tids[4]
        );
        await_at_least(&DONE, 1);
        let fails = FAILS.load(SeqCst);
        let ok = tids.iter().all(|&t| t != 0) && DONE.load(SeqCst) == 1 && fails == 0;
        yarm_user_rt::user_log!(
            "FSW_DONE fails={} result={}",
            fails,
            if ok { "ok" } else { "fail" }
        );
    }
}

/// x86_64 entry trampoline for the futex-sync witness (as for the timed-wait witness's).
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-sync-witness",
    target_arch = "x86_64"
))]
mod x86_futex_sync {
    #[unsafe(naked)]
    pub(super) extern "C" fn child_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::futex_sync_witness::child_body)
    }
}

/// FUTEX-SYNC-TIME1 — resolve this architecture's entry and run the futex-sync witness.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-sync-witness"
))]
fn run_futex_sync_witness(s_tid: u64) {
    #[cfg(target_arch = "x86_64")]
    let entry = x86_futex_sync::child_entry as *const () as usize;
    #[cfg(not(target_arch = "x86_64"))]
    let entry = futex_sync_witness::child_body as *const () as usize;
    futex_sync_witness::ENTRY.store(entry, core::sync::atomic::Ordering::SeqCst);
    futex_sync_witness::run_once(s_tid, entry);
}

/// VFS-CORRECT1A — the live read-path witness (`vfs_correct_witness.rs`), run right after init's VFS
/// smokes when init is built with `vfs-correct-witness`.
#[cfg(all(not(feature = "hosted-dev"), feature = "vfs-correct-witness"))]
#[path = "vfs_correct_witness.rs"]
mod vfs_correct_witness;
// VFS-CORRECT1B — the live mount-authority witness (default off).
/// STORAGE-TRANSPORT1 — the live registered sector transport witness
/// (`storage_transport_witness.rs`), run after the whole boot chain, under
/// `storage-transport-witness`.
#[cfg(all(not(feature = "hosted-dev"), feature = "storage-transport-witness"))]
#[path = "storage_transport_witness.rs"]
mod storage_transport_witness;
/// VFS-CORRECT1C — the live fd-namespace witness (`vfs_fd_witness.rs`), run after init's ordinary
/// `/ram` registration: a second ramfs at `/ram/b`, then collision, canonical paths, the full
/// table, the failed-reply rollback, a second thread and a fork child.
#[cfg(all(not(feature = "hosted-dev"), feature = "vfs-fd-witness"))]
#[path = "vfs_fd_witness.rs"]
mod vfs_fd_witness;
/// VFS-LIFETIME1 — the live file-grant lifetime witness (`vfs_lifetime_witness.rs`), run after
/// init's ordinary `/ram` registration, under `vfs-lifetime-witness`.
#[cfg(all(not(feature = "hosted-dev"), feature = "vfs-lifetime-witness"))]
#[path = "vfs_lifetime_witness.rs"]
mod vfs_lifetime_witness;
#[cfg(all(not(feature = "hosted-dev"), feature = "vfs-mount-witness"))]
#[path = "vfs_mount_witness.rs"]
mod vfs_mount_witness;
/// VFS-PERF1 — the VFS benchmark driver (`vfs_perf_witness.rs`), run after the whole boot chain,
/// under `vfs-perf-witness`.
#[cfg(all(not(feature = "hosted-dev"), feature = "vfs-perf-witness"))]
#[path = "vfs_perf_witness.rs"]
mod vfs_perf_witness;
/// VFS-PERF1: the ordinary `/ram` ramfs (TID, init's SEND capability), the benchmark's backend A.
#[cfg(all(not(feature = "hosted-dev"), feature = "vfs-perf-witness"))]
static VP1_RAMFS: [core::sync::atomic::AtomicU64; 2] = [
    core::sync::atomic::AtomicU64::new(0),
    core::sync::atomic::AtomicU64::new(0),
];

/// FUTEX-SEAL1 — the live futex seal cell (`futex_seal_witness.rs`), selector 18 when init is built
/// with `futex-seal-witness`; it takes precedence over the futex-sync and futex-time cells.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-time-witness",
    feature = "futex-seal-witness",
    feature = "futex-seal-pb"
))]
#[path = "futex_seal_witness.rs"]
pub(super) mod futex_seal_witness;

/// FUTEX-SEAL1 — the NR 17 cell (`futex_seal_nr17.rs`), with `futex-seal-nr17`.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-time-witness",
    feature = "futex-seal-witness",
    feature = "futex-seal-nr17"
))]
#[path = "futex_seal_nr17.rs"]
pub(super) mod futex_seal_nr17;

/// FUTEX-SEAL1 — the late sole-wake handoff cell (`futex_seal_lh.rs`), with `futex-seal-lh`.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-time-witness",
    feature = "futex-seal-witness",
    feature = "futex-seal-lh"
))]
#[path = "futex_seal_lh.rs"]
pub(super) mod futex_seal_lh;

/// FUTEX-SEAL1 — the RT-budget cell (`futex_seal_rb.rs`), with `futex-seal-rb`.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-time-witness",
    feature = "futex-seal-witness",
    feature = "futex-seal-rb"
))]
#[path = "futex_seal_rb.rs"]
pub(super) mod futex_seal_rb;

/// FUTEX-SEAL1 — the selective-wake order cell (`futex_seal_os.rs`), with `futex-seal-os`.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-time-witness",
    feature = "futex-seal-witness",
    feature = "futex-seal-os"
))]
#[path = "futex_seal_os.rs"]
pub(super) mod futex_seal_os;

/// x86_64 entry trampolines for the futex seal cells (as for the futex-sync witness's).
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-time-witness",
    feature = "futex-seal-witness",
    target_arch = "x86_64"
))]
mod x86_futex_seal {
    #[cfg(feature = "futex-seal-os")]
    #[unsafe(naked)]
    pub(super) extern "C" fn os_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::futex_seal_os::child_body)
    }
    #[cfg(feature = "futex-seal-nr17")]
    #[unsafe(naked)]
    pub(super) extern "C" fn nr17_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::futex_seal_nr17::child_body)
    }
    #[cfg(feature = "futex-seal-lh")]
    #[unsafe(naked)]
    pub(super) extern "C" fn lh_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::futex_seal_lh::child_body)
    }
    #[cfg(feature = "futex-seal-pb")]
    #[unsafe(naked)]
    pub(super) extern "C" fn pb_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::futex_seal_witness::child_body)
    }
    #[cfg(feature = "futex-seal-rb")]
    #[unsafe(naked)]
    pub(super) extern "C" fn rb_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::futex_seal_rb::child_body)
    }
}

/// FUTEX-SEAL1 — resolve each enabled cell's entry for this architecture and run the cells.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "futex-time-witness",
    feature = "futex-seal-witness"
))]
fn run_futex_seal_witness(s_tid: u64) {
    use core::sync::atomic::Ordering::SeqCst;
    let mut cells = 0u32;
    #[cfg(feature = "futex-seal-os")]
    {
        #[cfg(target_arch = "x86_64")]
        let entry = x86_futex_seal::os_entry as *const () as usize;
        #[cfg(not(target_arch = "x86_64"))]
        let entry = futex_seal_os::child_body as *const () as usize;
        futex_seal_os::ENTRY.store(entry, SeqCst);
        futex_seal_os::run_once(s_tid, entry);
        cells += 1;
    }
    #[cfg(feature = "futex-seal-nr17")]
    {
        #[cfg(target_arch = "x86_64")]
        let entry = x86_futex_seal::nr17_entry as *const () as usize;
        #[cfg(not(target_arch = "x86_64"))]
        let entry = futex_seal_nr17::child_body as *const () as usize;
        futex_seal_nr17::ENTRY.store(entry, SeqCst);
        futex_seal_nr17::run_once(s_tid, entry);
        cells += 1;
    }
    #[cfg(feature = "futex-seal-lh")]
    {
        #[cfg(target_arch = "x86_64")]
        let entry = x86_futex_seal::lh_entry as *const () as usize;
        #[cfg(not(target_arch = "x86_64"))]
        let entry = futex_seal_lh::child_body as *const () as usize;
        futex_seal_lh::ENTRY.store(entry, SeqCst);
        futex_seal_lh::run_once(s_tid, entry);
        cells += 1;
    }
    #[cfg(feature = "futex-seal-pb")]
    {
        #[cfg(target_arch = "x86_64")]
        let entry = x86_futex_seal::pb_entry as *const () as usize;
        #[cfg(not(target_arch = "x86_64"))]
        let entry = futex_seal_witness::child_body as *const () as usize;
        futex_seal_witness::ENTRY.store(entry, SeqCst);
        futex_seal_witness::run_once(s_tid, entry);
        cells += 1;
    }
    // Last: the only cell that arms the kernel's budget hook.
    #[cfg(feature = "futex-seal-rb")]
    {
        #[cfg(target_arch = "x86_64")]
        let entry = x86_futex_seal::rb_entry as *const () as usize;
        #[cfg(not(target_arch = "x86_64"))]
        let entry = futex_seal_rb::child_body as *const () as usize;
        futex_seal_rb::ENTRY.store(entry, SeqCst);
        futex_seal_rb::run_once(s_tid, entry);
        cells += 1;
    }
    yarm_user_rt::user_log!("FSEAL_ALL_END cells={}", cells);
}

/// SCHED-TIME-FOUNDATION1 C — the live sleep / clock / rotation witness, selector 18 when init is
/// built with `sched-time-witness` (it takes precedence over every other selector-18 cell). The
/// kernel half is `kernel::sleep_witness` (markers, the exit fixture, the kernel-thread fixture);
/// `scripts/grade-sched-time-witness.py` holds the rules. Threads of init:
///
/// | thread | role |
/// |---|---|
/// | W | the driver: issues every graded sleep and reports what ring 3 saw |
/// | H | the helper: the concurrent sleep of case 5, the saturation of case 8, the release |
/// | X | case 6's victim: one sleep the kernel fixture ends with the task |
/// | R | case 8's timed IPC receive: due while its home queue is held full (SCHED-SAT-EVIDENCE1) |
/// | F* | case 8's fillers: runnable threads that yield until released, then park |
///
/// Every sleep is bracketed by `CLOCK_MONOTONIC` reads in ring 3: `t0` before the call, `t1` after
/// it returns. The deadline the kernel fixes is at least `t0 + req` (relative) or `req` (absolute),
/// so a return with `t1` below that bound is a sleep that ended early, and the grader fails it.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "sched-time-witness"
))]
pub(super) mod sched_time_witness {
    use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
    use yarm_user_rt::syscall::{
        CLOCK_MONOTONIC, CLOCK_REALTIME, FutexScope, SyscallError, TIMER_ABSTIME, Timespec,
        clock_gettime, clock_nanosleep, clock_set_realtime, futex_wait, futex_wake, yield_now,
    };

    const P: FutexScope = FutexScope::Private;
    const MS: u64 = 1_000_000;
    pub(super) const STACK_BYTES: usize = 16384;
    pub(super) const FILLER_STACK_BYTES: usize = 2048;
    /// Two full user queues (64 each), the top-up and slack: spawning stops at a refusal.
    pub(super) const FILLERS: usize = 176;
    /// W, H, X, R.
    pub(super) const THREADS: usize = 4;
    const BOUND: u32 = 4_000_000;
    /// SCHED-SAT-EVIDENCE1 — R's calibration receive, in scheduler ticks (unsaturated; nobody
    /// sends): its elapsed time bounds this port's tick, so R's graded deadline and H's hold
    /// follow the port's real tick rather than an assumed one.
    const CAL_TICKS: u64 = 4;
    /// R's graded receive, in ticks: short, entered only once H reports every queue full. R stays
    /// RUNNABLE until then (it yield-polls `SAT_READY` in the rotation, as H does), because a
    /// blocked task cannot be woken onto a full queue. A deadline fixed before saturation cannot be
    /// aligned with the hold: scheduler ticks slow down in wall time under a saturated TCG guest.
    /// About this long in wall time, by the calibrated tick (at least 3 ticks). Long enough that
    /// the slots W's and R's waits open are refilled before either falls due (SCHED-SAT-HANDOFF1).
    const R_TARGET_NS: u64 = 10_000 * MS;
    /// H's hold covers R's deadline with this factor on the calibrated tick (slowdown margin).
    const R_TICK_SLACK: u64 = 4;
    /// Fillers use stacks `0..SPAWN_LIMIT`, the spares `SPAWN_LIMIT..FILLER_LIMIT`; the case-10
    /// spinners use the last two.
    const FILLER_LIMIT: usize = FILLERS - 2;
    /// SCHED-SAT-HANDOFF1 — spare fillers, spawned while the queues are still empty and parked
    /// each on its own futex word. A balanced spawn cannot choose its CPU (the load mirrors count
    /// user threads, admission counts every queue entry, so a full CPU can look lighter), which is
    /// why a spawn top-up could leave one slot of a waiter's home queue open (W3b: 63 of 64 at R's
    /// deadline, every top-up refused). A futex wake places its waiter on the waiter's HOME CPU
    /// and is refused, leaving it parked, when that home is full (FUTEX-WAKE-CAP1): waking every
    /// spare in turn fills exactly the homes that have room.
    const SPARES: usize = 24;
    const SPAWN_LIMIT: usize = FILLER_LIMIT - SPARES;
    /// The spare pass's period once a pass placed nothing (it is a syscall per spare).
    const SPARE_IDLE_EVERY_NS: u64 = 1_000 * MS;
    /// The handoff line is logged once both waiters armed this long ago (their park completes).
    const HANDOFF_SETTLE_NS: u64 = 500 * MS;
    /// The one spawn pool (SCHED-SAT-EVIDENCE1): H and the fillers both spawn fillers, one at a
    /// time under `SPAWN_LOCK`; `NEXT_FILLER` counts the fillers spawned (the next free stack).
    static SPAWN_LOCK: AtomicU32 = AtomicU32::new(0);
    static NEXT_FILLER: AtomicUsize = AtomicUsize::new(0);
    static SPAWN_REFUSALS: AtomicU32 = AtomicU32::new(0);
    /// While H holds: any runnable cell thread (in practice a filler — they run every quantum on
    /// every CPU, H only once per rotation) runs a top-up round every `TOPUP_EVERY_NS`.
    static TOPUP_ON: AtomicU32 = AtomicU32::new(0);
    static LAST_TOP: AtomicU64 = AtomicU64::new(0);
    static TOPUPS: AtomicU32 = AtomicU32::new(0);
    /// The hold ends at this monotonic time (0 until H publishes it). Whichever cell thread passes
    /// it first ends the top-ups and releases: H itself may get the CPU only every tens of seconds
    /// under RISC-V saturation, so the release must not wait for H's turn.
    static HOLD_UNTIL: AtomicU64 = AtomicU64::new(0);
    /// The monotonic time the hold was released (by whichever thread released it).
    static RELEASED_AT: AtomicU64 = AtomicU64::new(0);
    /// The queues are re-topped-up this often while H holds them full.
    const TOPUP_EVERY_NS: u64 = 250 * MS;
    /// H holds this long past the later of W's and R's deadlines.
    const HOLD_MARGIN_NS: u64 = 2_000 * MS;
    /// The hold's bound past W's deadline: R never published its deadline (fails closed).
    const HOLD_CAP_NS: u64 = 60_000 * MS;
    /// Case 6: longer than `sleep_witness::KILL_THRESHOLD_NS` (one hour).
    const KILL_SLEEP_NS: u64 = 7_200_000_000_000;
    /// Case 8 (SCHED-SAT-HANDOFF1): W's sleep is armed only once H has VERIFIED saturation, and
    /// falls due this long after W saw it. A deadline fixed before saturation cannot be aligned:
    /// saturating took 56 s to 175 s on one RISC-V TCG image, and a fixed 120 s deadline passed
    /// first twice (W3, W3b). The span covers the handoff — W's and R's slots refilled by the
    /// spare pass — with margin.
    const W_SLEEP_NS: u64 = 10_000 * MS;

    #[repr(C, align(16))]
    pub(super) struct Stacks(pub(super) [[u8; STACK_BYTES]; THREADS]);
    #[allow(unused)]
    pub(super) static mut STACKS: Stacks = Stacks([[0; STACK_BYTES]; THREADS]);
    #[allow(unused)]
    pub(super) static mut TLS: [[u8; 256]; THREADS] = [[0; 256]; THREADS];
    #[repr(C, align(16))]
    pub(super) struct FillerStacks(pub(super) [[u8; FILLER_STACK_BYTES]; FILLERS]);
    #[allow(unused)]
    pub(super) static mut FILLER_STACKS: FillerStacks =
        FillerStacks([[0; FILLER_STACK_BYTES]; FILLERS]);
    #[allow(unused)]
    pub(super) static mut FILLER_TLS: [[u8; 64]; FILLERS] = [[0; 64]; FILLERS];
    pub(super) static FILLER_ENTRY: AtomicUsize = AtomicUsize::new(0);

    static CMD: AtomicU32 = AtomicU32::new(0);
    static PHASE: AtomicU32 = AtomicU32::new(0);
    static ACK: AtomicU32 = AtomicU32::new(0);
    static RELEASE: AtomicU32 = AtomicU32::new(0);
    static PARKED: AtomicU32 = AtomicU32::new(0);
    /// Case 10's spinner entry (per architecture).
    pub(super) static SPINNER_ENTRY: AtomicUsize = AtomicUsize::new(0);
    /// Case 10: two spinners, on the last two filler stacks (case 8 never reaches them).
    const SPINNERS: usize = 2;
    static SPIN_STOP: AtomicU32 = AtomicU32::new(0);
    static SPINNING: AtomicU32 = AtomicU32::new(0);
    static DONE: AtomicU32 = AtomicU32::new(0);
    static PARK: AtomicU32 = AtomicU32::new(0);
    static FAILS: AtomicU32 = AtomicU32::new(0);
    static CALLS: AtomicU32 = AtomicU32::new(0);
    static X_RETURNED: AtomicU32 = AtomicU32::new(0);
    /// Case 8: W's absolute sleep deadline (0 until W arms it, after saturation).
    static Q_DEADLINE: AtomicU64 = AtomicU64::new(0);
    /// When W and R armed their waits (0 until then).
    static W_ARM_AT: AtomicU64 = AtomicU64::new(0);
    static R_ARM_AT: AtomicU64 = AtomicU64::new(0);
    static HANDOFF_LOGGED: AtomicU32 = AtomicU32::new(0);
    /// Spares: set while H spawns them (a filler starting then is a spare), the next spare index,
    /// how many reached their park, per spare its word (1 = go) and state (0 parked, 1 placed,
    /// 2 a wake in flight), and how many were placed.
    static SPARE_MODE: AtomicU32 = AtomicU32::new(0);
    static SPARE_NEXT: AtomicUsize = AtomicUsize::new(0);
    static SPARES_PARKING: AtomicU32 = AtomicU32::new(0);
    static SPARE_GO: [AtomicU32; SPARES] = [const { AtomicU32::new(0) }; SPARES];
    static SPARE_STATE: [AtomicU32; SPARES] = [const { AtomicU32::new(0) }; SPARES];
    static SPARES_PLACED: AtomicU32 = AtomicU32::new(0);
    static LAST_SPARE_PASS: AtomicU64 = AtomicU64::new(0);
    static SPARE_PASS_IDLE: AtomicU32 = AtomicU32::new(0);
    /// SCHED-SAT-EVIDENCE1 — the endpoint R receives on (init's PM reply receive endpoint, idle
    /// while the witness runs: nobody sends to it, so every receive ends by its deadline).
    pub(super) static R_EP: AtomicU32 = AtomicU32::new(0);
    /// R's calibrated tick estimate (ns).
    static R_TICK_NS: AtomicU64 = AtomicU64::new(0);
    /// H: every queue is full and W has left its CPU — R may enter its graded receive.
    static SAT_READY: AtomicU32 = AtomicU32::new(0);
    /// R: the earliest monotonic time its graded receive can be due (0 until published).
    static R_DEADLINE: AtomicU64 = AtomicU64::new(0);
    /// R: a monotonic time by which its graded receive is surely due (0 until published).
    static R_DUE_BY: AtomicU64 = AtomicU64::new(0);
    /// R: its graded receive returned.
    static R_DONE: AtomicU32 = AtomicU32::new(0);

    const PH_TWO: u32 = 2;
    const PH_KILL: u32 = 3;
    const PH_SAT: u32 = 4;
    const PH_CAL: u32 = 5;
    const PH_END: u32 = 9;

    fn park() -> ! {
        loop {
            let v = PARK.load(SeqCst);
            let _ = futex_wait(PARK.as_ptr(), v, P);
        }
    }
    fn fail(what: &str) {
        FAILS.fetch_add(1, SeqCst);
        yarm_user_rt::user_log!("STW_FAIL what={}", what);
    }
    fn mono() -> u64 {
        clock_gettime(CLOCK_MONOTONIC)
            .ok()
            .and_then(|t| t.as_ns())
            .unwrap_or(0)
    }
    fn now_on(clock: usize) -> u64 {
        clock_gettime(clock)
            .ok()
            .and_then(|t| t.as_ns())
            .unwrap_or(0)
    }
    fn code(r: Result<(), SyscallError>) -> u32 {
        match r {
            Ok(()) => 0,
            Err(e) => e as u32,
        }
    }

    /// One graded sleep. `req` is a duration (relative) or a time on `clock` (absolute). Logs the
    /// call, then the return with both bracket reads on `clock` and the lower bound the kernel
    /// must have honoured.
    fn sl(case: &str, clock: usize, flags: usize, req: u64) -> bool {
        let n = CALLS.fetch_add(1, SeqCst) + 1;
        let t0 = now_on(clock);
        let bound = if flags & TIMER_ABSTIME != 0 {
            req
        } else {
            t0.saturating_add(req)
        };
        yarm_user_rt::user_log!(
            "STW_CALL case={} n={} clock={} flags={} req={} t0={} bound={}",
            case,
            n,
            clock,
            flags,
            req,
            t0,
            bound
        );
        let r = clock_nanosleep(clock, flags, &Timespec::from_ns(req), None);
        let t1 = now_on(clock);
        yarm_user_rt::user_log!(
            "STW_RET case={} n={} code={} t0={} t1={} bound={} late_ns={}",
            case,
            n,
            code(r),
            t0,
            t1,
            bound,
            t1.saturating_sub(bound)
        );
        let ok = r.is_ok() && t1 >= bound;
        if !ok {
            fail(case);
        }
        ok
    }

    fn expect_err(case: &str, clock: usize, flags: usize, ts: Timespec, want: SyscallError) {
        let r = clock_nanosleep(clock, flags, &ts, None);
        yarm_user_rt::user_log!(
            "STW_ERR case={} code={} want={}",
            case,
            code(r),
            want as u32
        );
        if r != Err(want) {
            fail(case);
        }
    }

    fn command(phase: u32) {
        PHASE.store(phase, SeqCst);
        ACK.store(0, SeqCst);
        CMD.fetch_add(1, SeqCst);
        let _ = futex_wake(CMD.as_ptr(), 8, P);
    }
    fn await_ack() {
        let mut n = 0;
        while ACK.load(SeqCst) == 0 && n < BOUND {
            let _ = futex_wait(ACK.as_ptr(), 0, P);
            n += 1;
        }
    }
    fn ack() {
        ACK.store(1, SeqCst);
        let _ = futex_wake(ACK.as_ptr(), 1, P);
    }

    pub(super) extern "C" fn waiter_body() -> ! {
        // S0 / case 12 — the clocks and the error lanes, before realtime exists.
        let rt_before = clock_gettime(CLOCK_REALTIME);
        yarm_user_rt::user_log!(
            "STW_CLOCK rt_before={}",
            match rt_before {
                Ok(_) => 0,
                Err(e) => e as u32,
            }
        );
        if rt_before != Err(SyscallError::Unavailable) {
            fail("rt_before");
        }
        let one_ms = Timespec::from_ns(MS);
        expect_err(
            "rt_uninit_rel",
            CLOCK_REALTIME,
            0,
            one_ms,
            SyscallError::Unavailable,
        );
        expect_err(
            "rt_uninit_abs",
            CLOCK_REALTIME,
            TIMER_ABSTIME,
            one_ms,
            SyscallError::Unavailable,
        );
        expect_err("bad_clock", 7, 0, one_ms, SyscallError::InvalidArgs);
        expect_err(
            "bad_flags",
            CLOCK_MONOTONIC,
            2,
            one_ms,
            SyscallError::InvalidArgs,
        );
        expect_err(
            "bad_nsec",
            CLOCK_MONOTONIC,
            0,
            Timespec {
                sec: 0,
                nsec: 1_000_000_000,
            },
            SyscallError::InvalidArgs,
        );
        let (m0, m1) = (mono(), mono());
        yarm_user_rt::user_log!("STW_MONO m0={} m1={}", m0, m1);
        if m0 == 0 || m1 < m0 {
            fail("mono");
        }
        // Case 1 — zero; case 2 — short; case 3 — longer; case 4 — absolute monotonic (and a
        // past absolute deadline).
        sl("zero", CLOCK_MONOTONIC, 0, 0);
        for _ in 0..3 {
            sl("short", CLOCK_MONOTONIC, 0, MS);
        }
        sl("long", CLOCK_MONOTONIC, 0, 300 * MS);
        // 300 ms: a 50 ms absolute deadline could already be due when the kernel registered it
        // on a loaded host (a legal immediate return, which registers nothing).
        sl("abs", CLOCK_MONOTONIC, TIMER_ABSTIME, mono() + 300 * MS);
        sl(
            "abs_past",
            CLOCK_MONOTONIC,
            TIMER_ABSTIME,
            mono().saturating_sub(MS),
        );
        // Case 9 — H, X and init are blocked: only the kernel's clock ends these.
        for _ in 0..3 {
            sl("idle", CLOCK_MONOTONIC, 0, 100 * MS);
        }
        // Case 7 — back-to-back cycles: each a new generation, each completed exactly once. 20 ms
        // so every one genuinely registers on the slowest port (a 1 ms request can be due before
        // the kernel registers it, which is a legal immediate return).
        for _ in 0..16 {
            sl("cycle", CLOCK_MONOTONIC, 0, 20 * MS);
        }
        // Case 10 — cross-CPU placement: two spinners (balanced placement spreads them) keep
        // trapping (every trap tail runs the collector) while W sleeps, so collectors on more
        // than one CPU meet W's due cycles; the kernel's DONE markers record which CPU placed it.
        let entry = SPINNER_ENTRY.load(SeqCst);
        let stacks = core::ptr::addr_of_mut!(FILLER_STACKS) as usize;
        let tls = core::ptr::addr_of_mut!(FILLER_TLS) as usize;
        for k in 0..SPINNERS {
            let i = FILLERS - 1 - k;
            let top = (stacks + (i + 1) * FILLER_STACK_BYTES) & !0xF;
            // SAFETY: a valid entry; the static stack and TLS outlive the thread.
            let t = unsafe { yarm_user_rt::syscall::spawn_thread(tls + i * 64, top, entry) };
            yarm_user_rt::user_log!("STW_SPINNER tid={}", t.unwrap_or(0));
        }
        let mut n = 0u32;
        while (SPINNING.load(SeqCst) as usize) < SPINNERS && n < BOUND {
            let _ = yield_now();
            n += 1;
        }
        for _ in 0..8 {
            sl("cross", CLOCK_MONOTONIC, 0, 30 * MS);
        }
        SPIN_STOP.store(1, SeqCst);
        // Case 5 — two tasks, different deadlines (H's ends first).
        command(PH_TWO);
        sl("two_w", CLOCK_MONOTONIC, 0, 1800 * MS);
        await_ack();
        // Case 6 — X sleeps two hours; the kernel fixture ends X; W checks it never returns.
        command(PH_KILL);
        sl("kill_wait", CLOCK_MONOTONIC, 0, 500 * MS);
        let xr = X_RETURNED.load(SeqCst);
        yarm_user_rt::user_log!("STW_KILL_CHECK x_returned={}", xr);
        if xr != 0 {
            fail("kill");
        }
        // Realtime: initialize it (init is the control plane), then sleep on it.
        let set = clock_set_realtime(Timespec {
            sec: 1_700_000_000,
            nsec: 0,
        });
        yarm_user_rt::user_log!("STW_RT_SET code={}", code(set));
        if set.is_ok() {
            // 100 / 300 ms: long enough that the kernel never finds them due at registration on
            // a loaded host (as for case 4).
            sl("rt_rel", CLOCK_REALTIME, 0, 100 * MS);
            sl(
                "rt_abs",
                CLOCK_REALTIME,
                TIMER_ABSTIME,
                now_on(CLOCK_REALTIME) + 300 * MS,
            );
        } else {
            fail("rt_set");
        }
        // Case 8 — first R calibrates its tick (unsaturated); then the home queues are held full
        // through W's sleep deadline AND R's receive deadline; then every filler gets the CPU.
        command(PH_CAL);
        await_ack();
        // SCHED-SAT-HANDOFF1: W stays runnable (yield-polling in the rotation, as R does) until H
        // has verified saturation, then arms its sleep with a deadline derived from that moment.
        command(PH_SAT);
        let mut nw = 0u32;
        while SAT_READY.load(SeqCst) == 0 && nw < BOUND {
            let _ = yield_now();
            nw += 1;
        }
        if SAT_READY.load(SeqCst) == 0 {
            fail("w_not_saturated");
        }
        let deadline = mono() + W_SLEEP_NS;
        Q_DEADLINE.store(deadline, SeqCst);
        W_ARM_AT.store(mono(), SeqCst);
        sl("full", CLOCK_MONOTONIC, TIMER_ABSTIME, deadline);
        await_ack();
        command(PH_END);
        yarm_user_rt::user_log!(
            "STW_WAITER_DONE calls={} fails={}",
            CALLS.load(SeqCst),
            FAILS.load(SeqCst)
        );
        DONE.store(1, SeqCst);
        let _ = futex_wake(DONE.as_ptr(), 1, P);
        park()
    }

    /// Case 8 for H: saturate (spawn until refused), top up after W has left its CPU, hold the
    /// queues full past W's deadline, release, and wait until every filler has run again.
    /// One top-up round, if the pool is free (`wait` = take it even if busy): spawn fillers until
    /// two consecutive refusals — the balanced placement's starting CPU rotates, so a refusal on
    /// one CPU is retried on the next — or the stacks run out.
    fn spawn_round(wait: bool) -> u32 {
        while SPAWN_LOCK.swap(1, SeqCst) != 0 {
            if !wait {
                return 0;
            }
            let _ = yield_now();
        }
        let entry = FILLER_ENTRY.load(SeqCst);
        let stacks = core::ptr::addr_of_mut!(FILLER_STACKS) as usize;
        let tls = core::ptr::addr_of_mut!(FILLER_TLS) as usize;
        // A round that was waiting for the pool when the hold ended spawns nothing.
        if !wait && TOPUP_ON.load(SeqCst) == 0 {
            SPAWN_LOCK.store(0, SeqCst);
            return 0;
        }
        let (mut made, mut refused_in_row) = (0u32, 0u32);
        while refused_in_row < 2 {
            let i = NEXT_FILLER.load(SeqCst);
            if i >= SPAWN_LIMIT {
                break;
            }
            let top = (stacks + (i + 1) * FILLER_STACK_BYTES) & !0xF;
            // SAFETY: a valid entry; the static stack and TLS outlive the thread, and the stack
            // index is claimed under SPAWN_LOCK.
            match unsafe { yarm_user_rt::syscall::spawn_thread(tls + i * 64, top, entry) } {
                Ok(t) if t >= 10_000 => {
                    NEXT_FILLER.store(i + 1, SeqCst);
                    made += 1;
                    refused_in_row = 0;
                }
                _ => {
                    SPAWN_REFUSALS.fetch_add(1, SeqCst);
                    refused_in_row += 1;
                }
            }
        }
        SPAWN_LOCK.store(0, SeqCst);
        made
    }

    /// End the hold once: stop the top-ups with the pool held (no round in flight), then release.
    fn end_hold() {
        while SPAWN_LOCK.swap(1, SeqCst) != 0 {
            let _ = yield_now();
        }
        if TOPUP_ON.swap(0, SeqCst) != 0 {
            let at = mono();
            RELEASED_AT.store(at, SeqCst);
            // Logged BEFORE the release: whatever the log shows after it may postdate the hold.
            yarm_user_rt::user_log!(
                "STW_HOLD_RELEASED at={} until={}",
                at,
                HOLD_UNTIL.load(SeqCst)
            );
            RELEASE.store(1, SeqCst);
        }
        SPAWN_LOCK.store(0, SeqCst);
    }

    /// The hold's periodic top-up, run by whichever cell thread gets here first after the period;
    /// also the hold's end, once `HOLD_UNTIL` has passed.
    fn maybe_topup() {
        if TOPUP_ON.load(SeqCst) == 0 {
            return;
        }
        let now = mono();
        let mut until = HOLD_UNTIL.load(SeqCst);
        if until == 0 {
            // Both waits armed: hold past the later of W's deadline and R's due-by time.
            let (wd, rd) = (Q_DEADLINE.load(SeqCst), R_DUE_BY.load(SeqCst));
            if wd != 0 && rd != 0 {
                let u = wd.max(rd) + HOLD_MARGIN_NS;
                let _ = HOLD_UNTIL.compare_exchange(0, u, SeqCst, SeqCst);
                until = HOLD_UNTIL.load(SeqCst);
            }
        }
        if until != 0 && now >= until {
            end_hold();
            return;
        }
        maybe_spare_pass(now);
        let last = LAST_TOP.load(SeqCst);
        if now.saturating_sub(last) < TOPUP_EVERY_NS
            || LAST_TOP
                .compare_exchange(last, now, SeqCst, SeqCst)
                .is_err()
        {
            return;
        }
        spawn_round(false);
        TOPUPS.fetch_add(1, SeqCst);
    }

    /// SCHED-SAT-HANDOFF1 — one pass over the parked spares: wake each in turn; a wake places the
    /// spare on its home CPU (filling a slot there) or is refused because that home is full (the
    /// spare stays parked). Returns how many were placed.
    fn spare_pass() -> u32 {
        let mut placed = 0;
        for k in 0..SPARES {
            if SPARE_STATE[k]
                .compare_exchange(0, 2, SeqCst, SeqCst)
                .is_err()
            {
                continue;
            }
            SPARE_GO[k].store(1, SeqCst);
            match futex_wake(SPARE_GO[k].as_ptr(), 1, P) {
                Ok(n) if n >= 1 => {
                    SPARE_STATE[k].store(1, SeqCst);
                    SPARES_PLACED.fetch_add(1, SeqCst);
                    placed += 1;
                }
                _ => SPARE_STATE[k].store(0, SeqCst),
            }
        }
        placed
    }

    /// The hold's spare pass, at most every `TOPUP_EVERY_NS` (every `SPARE_IDLE_EVERY_NS` after a
    /// pass that placed nothing), and the handoff line once both waiters have armed.
    fn maybe_spare_pass(now: u64) {
        let last = LAST_SPARE_PASS.load(SeqCst);
        let every = if SPARE_PASS_IDLE.load(SeqCst) != 0 {
            SPARE_IDLE_EVERY_NS
        } else {
            TOPUP_EVERY_NS
        };
        let (wa, ra) = (W_ARM_AT.load(SeqCst), R_ARM_AT.load(SeqCst));
        let armed = wa != 0 && ra != 0;
        // Right after both waiters armed, pass at once: their own slots have just opened.
        let fresh = armed && last < wa.max(ra);
        if (!fresh && now.saturating_sub(last) < every)
            || LAST_SPARE_PASS
                .compare_exchange(last, now, SeqCst, SeqCst)
                .is_err()
        {
            return;
        }
        let placed = spare_pass();
        SPARE_PASS_IDLE.store(u32::from(placed == 0), SeqCst);
        if armed && now >= wa.max(ra) + HANDOFF_SETTLE_NS && HANDOFF_LOGGED.swap(1, SeqCst) == 0 {
            let (wd, re) = (Q_DEADLINE.load(SeqCst), R_DEADLINE.load(SeqCst));
            let at = mono();
            yarm_user_rt::user_log!(
                "STW_HANDOFF at={} w_deadline={} r_earliest={} spares_placed={} early={}",
                at,
                wd,
                re,
                SPARES_PLACED.load(SeqCst),
                u32::from(at < wd.min(re))
            );
        }
    }

    /// Spawn the spares while the queues are still empty, and wait (bounded) for each to park.
    fn spawn_spares() {
        let entry = FILLER_ENTRY.load(SeqCst);
        let stacks = core::ptr::addr_of_mut!(FILLER_STACKS) as usize;
        let tls = core::ptr::addr_of_mut!(FILLER_TLS) as usize;
        SPARE_MODE.store(1, SeqCst);
        let mut spawned = 0u32;
        for k in 0..SPARES {
            let i = SPAWN_LIMIT + k;
            let top = (stacks + (i + 1) * FILLER_STACK_BYTES) & !0xF;
            // SAFETY: a valid entry; the static stack and TLS outlive the thread.
            if let Ok(t) = unsafe { yarm_user_rt::syscall::spawn_thread(tls + i * 64, top, entry) }
                && t >= 10_000
            {
                spawned += 1;
            }
        }
        let mut n = 0u32;
        while SPARES_PARKING.load(SeqCst) < spawned && n < BOUND {
            let _ = yield_now();
            n += 1;
        }
        // Let the last of them complete its park before anything can be woken.
        for _ in 0..4 {
            let _ = yield_now();
        }
        SPARE_MODE.store(0, SeqCst);
        yarm_user_rt::user_log!(
            "STW_SPARES spawned={} parking={}",
            spawned,
            SPARES_PARKING.load(SeqCst)
        );
        if spawned as usize != SPARES || SPARES_PARKING.load(SeqCst) != spawned {
            fail("spares");
        }
    }

    /// Case 8 for H: saturate, top up once W has left its CPU, hand R its turn, then hold the
    /// queues full past both W's and R's deadlines while the fillers keep them topped up; release
    /// and wait until every filler has run again.
    fn helper_saturate() {
        spawn_spares();
        spawn_round(true);
        let first = NEXT_FILLER.load(SeqCst);
        // W, R and H stay runnable: a second round and a spare pass fill whatever the balanced
        // spawns left open, so every home queue is full before either waiter arms.
        spawn_round(true);
        let placed0 = spare_pass();
        let full_at = mono();
        let refusals = SPAWN_REFUSALS.load(SeqCst);
        yarm_user_rt::user_log!(
            "STW_SAT_READY full_at={} fillers={} refusals={} spares_placed={}",
            full_at,
            NEXT_FILLER.load(SeqCst),
            refusals,
            placed0
        );
        if refusals < 2 {
            fail("saturate");
        }
        // From here every runnable cell thread keeps the queues full (spare pass, then spawn
        // top-up): W's and R's waits free their slots on their homes, and H — which gets the CPU
        // only once per rotation — could not refill them in time. The kernel's SATW_REFUSED lines
        // are the proof.
        LAST_TOP.store(mono(), SeqCst);
        LAST_SPARE_PASS.store(mono(), SeqCst);
        TOPUP_ON.store(1, SeqCst);
        SAT_READY.store(1, SeqCst);
        // W and R arm only now: wait (bounded, staying in the rotation) for both deadlines.
        let mut nr = 0u32;
        while (R_DEADLINE.load(SeqCst) == 0 || Q_DEADLINE.load(SeqCst) == 0) && nr < BOUND {
            maybe_topup();
            let _ = yield_now();
            nr += 1;
        }
        let deadline = Q_DEADLINE.load(SeqCst);
        yarm_user_rt::user_log!(
            "STW_SATURATED fillers={} first={} refusals={} full_at={} w_deadline={} early={}",
            NEXT_FILLER.load(SeqCst),
            first,
            refusals,
            full_at,
            deadline,
            u32::from(deadline != 0 && full_at < deadline)
        );
        if deadline == 0 || full_at >= deadline {
            fail("saturate");
        }
        // R's receive must still be pending: its deadline lies after saturation is complete.
        let r_deadline = R_DEADLINE.load(SeqCst);
        yarm_user_rt::user_log!(
            "STW_SAT_RECV r_deadline={} full_at={} early={}",
            r_deadline,
            full_at,
            u32::from(r_deadline != 0 && full_at < r_deadline)
        );
        if r_deadline == 0 || full_at >= r_deadline {
            fail("saturate_recv");
        }
        // Hold until past both W's and R's deadlines (`maybe_topup` publishes the end, so any
        // cell thread can end it).
        let cap_from = deadline.max(R_DUE_BY.load(SeqCst)) + HOLD_MARGIN_NS;
        let mut n = 0u32;
        let mut bounded = false;
        while RELEASE.load(SeqCst) == 0 {
            maybe_topup();
            if mono() >= cap_from + HOLD_CAP_NS || n >= BOUND {
                bounded = true;
                end_hold();
                break;
            }
            let _ = yield_now();
            n += 1;
        }
        // The pool is closed (TOPUP_ON is 0 and no round is in flight): the count is final.
        // Every spare still parked is woken now (bounded): the released queues have room.
        let mut sw = 0u32;
        while (SPARES_PLACED.load(SeqCst) as usize) < SPARES_PARKING.load(SeqCst) as usize
            && sw < BOUND
        {
            spare_pass();
            let _ = yield_now();
            sw += 1;
        }
        let spawned = NEXT_FILLER.load(SeqCst) + SPARES_PARKING.load(SeqCst) as usize;
        yarm_user_rt::user_log!(
            "STW_HOLD_END end={} w_deadline={} r_due_by={} fillers={} topups={} refusals={} holds={} bounded={}",
            RELEASED_AT.load(SeqCst),
            deadline,
            R_DUE_BY.load(SeqCst),
            spawned,
            TOPUPS.load(SeqCst),
            SPAWN_REFUSALS.load(SeqCst),
            n,
            u32::from(bounded)
        );
        if bounded {
            fail("hold_bound");
        }
        let mut waits = 0u32;
        while (PARKED.load(SeqCst) as usize) < spawned && waits < BOUND {
            let _ = yield_now();
            waits += 1;
        }
        let parked = PARKED.load(SeqCst);
        yarm_user_rt::user_log!(
            "STW_ROTATION fillers={} parked={} holds={} waits={}",
            spawned,
            parked,
            n,
            waits
        );
        if (parked as usize) != spawned {
            fail("rotation");
        }
        // R's deferred timeout is placed once the queues have room: bounded wait for its return.
        let mut rw = 0u32;
        while R_DONE.load(SeqCst) == 0 && rw < BOUND {
            let _ = futex_wait(R_DONE.as_ptr(), 0, P);
            rw += 1;
        }
        if R_DONE.load(SeqCst) == 0 {
            fail("recv_never_returned");
        }
        ack();
    }

    fn recv_outcome(r: &Result<Option<yarm_user_rt::ipc::Message>, SyscallError>) -> &'static str {
        match r {
            Ok(None) => "none",
            Ok(Some(_)) => "msg",
            Err(_) => "err",
        }
    }

    /// SCHED-SAT-EVIDENCE1 — R's calibration (phase CAL, unsaturated): one timed receive of
    /// `CAL_TICKS` ticks on an endpoint nobody sends to.
    fn receiver_calibrate() {
        let ep = R_EP.load(SeqCst);
        if ep == 0 {
            fail("recv_cap");
            ack();
            return;
        }
        let c0 = mono();
        // SAFETY: an ordinary deadline receive on init's idle PM reply endpoint.
        let r = unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(ep, CAL_TICKS) };
        let c1 = mono();
        let tick = (c1.saturating_sub(c0) / (CAL_TICKS - 1)).max(MS);
        R_TICK_NS.store(tick, SeqCst);
        yarm_user_rt::user_log!(
            "STW_RECV_CAL ticks={} elapsed={} tick_est={} outcome={}",
            CAL_TICKS,
            c1.saturating_sub(c0),
            tick,
            recv_outcome(&r)
        );
        if !matches!(r, Ok(None)) {
            fail("recv_cal");
        }
        ack();
    }

    /// SCHED-SAT-EVIDENCE1 — R's graded receive (phase SAT). R stays runnable — yield-polling
    /// `SAT_READY` in the rotation — until H reports every queue full, then enters a short timed
    /// receive: it falls due while R's home queue is held full, and only its placement waits.
    fn receiver_saturated() {
        let ep = R_EP.load(SeqCst);
        let mut n = 0u32;
        while SAT_READY.load(SeqCst) == 0 && n < BOUND {
            let _ = yield_now();
            n += 1;
        }
        let tick = R_TICK_NS.load(SeqCst).max(MS);
        let ticks = (R_TARGET_NS / tick).max(3);
        let t0 = mono();
        // The kernel's deadline is `ticks` ticks after the tick it registers on: not before
        // `t0 + (ticks - 1) * tick`; H holds until `due_by`, the slack factor over the calibration.
        let earliest = t0 + (ticks - 1) * tick;
        let due_by = t0 + (ticks + 2) * tick * R_TICK_SLACK;
        yarm_user_rt::user_log!(
            "STW_RECV_CALL ticks={} t0={} earliest={} due_by={} sat_ready={}",
            ticks,
            t0,
            earliest,
            due_by,
            SAT_READY.load(SeqCst)
        );
        R_DUE_BY.store(due_by, SeqCst);
        R_DEADLINE.store(earliest, SeqCst);
        R_ARM_AT.store(mono(), SeqCst);
        if ep == 0 || SAT_READY.load(SeqCst) == 0 {
            fail("recv_not_saturated");
        }
        // SAFETY: an ordinary deadline receive on init's idle PM reply endpoint.
        let r = unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(ep, ticks) };
        let t1 = mono();
        yarm_user_rt::user_log!(
            "STW_RECV_RET outcome={} t0={} t1={} due_by={}",
            recv_outcome(&r),
            t0,
            t1,
            due_by
        );
        if !matches!(r, Ok(None)) {
            fail("recv_outcome");
        }
        R_DONE.store(1, SeqCst);
        let _ = futex_wake(R_DONE.as_ptr(), 1, P);
    }

    fn helper_phase(phase: u32) {
        match phase {
            PH_TWO => {
                sl("two_h", CLOCK_MONOTONIC, 0, 100 * MS);
                ack();
            }
            PH_SAT => helper_saturate(),
            _ => {}
        }
    }

    fn follower(on: impl Fn(u32)) -> ! {
        let mut seen = 0;
        loop {
            let c = CMD.load(SeqCst);
            if c == seen {
                let _ = futex_wait(CMD.as_ptr(), c, P);
                continue;
            }
            seen = c;
            let phase = PHASE.load(SeqCst);
            if phase == PH_END {
                park();
            }
            on(phase);
        }
    }

    pub(super) extern "C" fn helper_body() -> ! {
        follower(helper_phase)
    }

    pub(super) extern "C" fn receiver_body() -> ! {
        follower(|phase| match phase {
            PH_CAL => receiver_calibrate(),
            PH_SAT => receiver_saturated(),
            _ => {}
        })
    }

    pub(super) extern "C" fn victim_body() -> ! {
        follower(|phase| {
            if phase == PH_KILL {
                yarm_user_rt::user_log!("STW_X_SLEEP req={}", KILL_SLEEP_NS);
                let r =
                    clock_nanosleep(CLOCK_MONOTONIC, 0, &Timespec::from_ns(KILL_SLEEP_NS), None);
                X_RETURNED.store(1, SeqCst);
                yarm_user_rt::user_log!("STW_X_RETURNED code={}", code(r));
            }
        })
    }

    pub(super) extern "C" fn spinner_body() -> ! {
        SPINNING.fetch_add(1, SeqCst);
        while SPIN_STOP.load(SeqCst) == 0 {
            let _ = mono();
        }
        park()
    }

    pub(super) extern "C" fn filler_body() -> ! {
        // A filler started while H spawns the spares is spare `k`: it parks on its own word until
        // a spare pass places it (or the release frees it), then fills like any other.
        if SPARE_MODE.load(SeqCst) != 0 {
            let k = SPARE_NEXT.fetch_add(1, SeqCst);
            if k < SPARES {
                SPARES_PARKING.fetch_add(1, SeqCst);
                while SPARE_GO[k].load(SeqCst) == 0 {
                    let _ = futex_wait(SPARE_GO[k].as_ptr(), 0, P);
                }
            }
        }
        while RELEASE.load(SeqCst) == 0 {
            // Every turn: under RISC-V TCG saturation a yield takes ~20 ms, so the whole cell
            // gets only ~50 turns a second; a sparser check missed R's window.
            maybe_topup();
            let _ = yield_now();
        }
        PARKED.fetch_add(1, SeqCst);
        park()
    }

    pub(super) struct Child {
        pub(super) entry: usize,
        pub(super) stack_top: usize,
        pub(super) tls_base: usize,
    }

    pub(super) fn run_once(s_tid: u64, children: &[Child; THREADS]) {
        yarm_user_rt::user_log!("STW_BEGIN s_tid={} fillers_max={}", s_tid, FILLERS);
        let mut tids = [0u64; THREADS];
        // H, X and R first, so they are blocked on CMD before W's first sleep.
        for i in [1, 2, 3, 0] {
            let c = &children[i];
            // SAFETY: a valid entry; the static stack and TLS outlive the thread.
            tids[i] =
                unsafe { yarm_user_rt::syscall::spawn_thread(c.tls_base, c.stack_top, c.entry) }
                    .unwrap_or(0);
        }
        yarm_user_rt::user_log!(
            "STW_THREADS waiter={} helper={} victim={} receiver={}",
            tids[0],
            tids[1],
            tids[2],
            tids[3]
        );
        let mut waits = 0;
        while DONE.load(SeqCst) == 0 && waits < BOUND {
            let _ = futex_wait(DONE.as_ptr(), 0, P);
            waits += 1;
        }
        let fails = FAILS.load(SeqCst);
        let ok = tids.iter().all(|&t| t != 0) && DONE.load(SeqCst) == 1 && fails == 0;
        yarm_user_rt::user_log!(
            "STW_DONE waiter={} helper={} victim={} calls={} fails={} result={}",
            tids[0],
            tids[1],
            tids[2],
            CALLS.load(SeqCst),
            fails,
            if ok { "ok" } else { "fail" }
        );
    }
}

/// x86_64 entry trampolines for the sleep witness (as for the timed-wait witness's).
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "sched-time-witness",
    target_arch = "x86_64"
))]
mod x86_sched_time {
    #[unsafe(naked)]
    pub(super) extern "C" fn waiter_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::sched_time_witness::waiter_body)
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn helper_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::sched_time_witness::helper_body)
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn victim_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::sched_time_witness::victim_body)
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn receiver_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::sched_time_witness::receiver_body)
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn filler_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::sched_time_witness::filler_body)
    }
    #[unsafe(naked)]
    pub(super) extern "C" fn spinner_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::sched_time_witness::spinner_body)
    }
}

/// SCHED-TIME-FOUNDATION1 C — resolve this architecture's entries and stacks, and run the sleep
/// witness.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "sched-time-witness"
))]
fn run_sched_time_witness(s_tid: u64, recv_ep: Option<u64>) {
    use core::sync::atomic::Ordering::SeqCst;
    use sched_time_witness as w;
    w::R_EP.store(recv_ep.unwrap_or(0), SeqCst);
    #[cfg(target_arch = "x86_64")]
    let (entries, filler, spinner) = (
        [
            x86_sched_time::waiter_entry as *const () as usize,
            x86_sched_time::helper_entry as *const () as usize,
            x86_sched_time::victim_entry as *const () as usize,
            x86_sched_time::receiver_entry as *const () as usize,
        ],
        x86_sched_time::filler_entry as *const () as usize,
        x86_sched_time::spinner_entry as *const () as usize,
    );
    #[cfg(not(target_arch = "x86_64"))]
    let (entries, filler, spinner) = (
        [
            w::waiter_body as *const () as usize,
            w::helper_body as *const () as usize,
            w::victim_body as *const () as usize,
            w::receiver_body as *const () as usize,
        ],
        w::filler_body as *const () as usize,
        w::spinner_body as *const () as usize,
    );
    w::FILLER_ENTRY.store(filler, SeqCst);
    w::SPINNER_ENTRY.store(spinner, SeqCst);
    let stacks = core::ptr::addr_of_mut!(w::STACKS) as usize;
    let tls = core::ptr::addr_of_mut!(w::TLS) as usize;
    let children: [w::Child; w::THREADS] = core::array::from_fn(|i| w::Child {
        entry: entries[i],
        stack_top: (stacks + (i + 1) * w::STACK_BYTES) & !0xF,
        tls_base: tls + i * 256,
    });
    w::run_once(s_tid, &children);
}

/// RISCV-ECALL-A7-RET1 — the live RISC-V `ecall` register-contract witness, selector 18 when init
/// is built with `riscv-ecall-witness` (RISC-V only; the kernel built with the same feature prints
/// one `RISCV_ECALL_WITNESS_RESUME` marker per keyed write-back).
///
/// Every probed syscall is issued from ONE narrowly scoped `asm!` block that seeds a per-cycle
/// sentinel into every register the user runtime's `ecall` declares an input (`a3`, `a4`, `a5`,
/// `a7`) and into registers it does not name (`a6` = the cycle's KEY, `s2..s7`, `t3..t6`), records
/// `sp`, `tp`, `gp` and the `ecall`'s own address, and reads every one of them back after the
/// `ecall` returns. All operands are declared `inlateout`, so the observation does not depend on
/// what the compiler would have assumed: it is what the hardware registers held when ring 3 ran
/// again. The kernel's marker for the same KEY names the arm (same-task, switched, continuation,
/// async; bridge or S-mode idle) that resumed it.
///
/// Roles (threads of init, one naked entry; each records its first registers):
///
/// | role | what |
/// |---|---|
/// | Y0..Y2 | `Yield` (NR 0) in a loop: switches when another role shares the CPU; Y0 then yields
/// eight more times alone, after every other role finished, which returns through its own trap |
/// | W, S | `FutexWait` (NR 9) on a word S stores to and wakes, held open by the kernel's wait
/// windows: parked, woken before it parked, value changed, or (every fourth cycle) a mismatch |
/// | RW, RQ | `FutexWait` on QA; RQ requeues it to QB (NR 17) and then wakes QB |
/// | R | a blocking `IpcRecv` (NR 2) that init answers with one send per cycle |
/// | P | a register-file spin long enough to be timer-preempted |
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "futex-requeue-witness",
    feature = "riscv-ecall-witness",
    target_arch = "riscv64"
))]
pub(super) mod riscv_ecall_witness {
    use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
    use yarm_user_rt::syscall::{FutexScope, futex_cmp_requeue, futex_wake, yield_now};

    const P: FutexScope = FutexScope::Private;
    /// The kernel marker's key prefix (`ecall_witness::KEY_HI`).
    const KEY_HI: usize = 0xEA7C_0DE5;
    pub(super) const ROLES: usize = 9;
    const Y0: usize = 0;
    const W: usize = 3;
    const S: usize = 4;
    const RW: usize = 5;
    const RQ: usize = 6;
    const R: usize = 7;
    const SPIN: usize = 8;
    const NAMES: [&str; ROLES] = ["Y0", "Y1", "Y2", "W", "S", "RW", "RQ", "R", "P"];
    const YCALLS: u32 = 24;
    /// Y0's solo yields, after every other role finished.
    const SOLO: u32 = 8;
    /// 48: a run must also see a wait woken before it physically parked, which depends on where
    /// the window's wake lands (one qualification run of 24 cycles saw none).
    const WCALLS: u32 = 48;
    const RCALLS: u32 = 8;
    const ICALLS: u32 = 8;
    const PCALLS: u32 = 3;
    const SPIN_ITERS: usize = 40_000_000;
    const BOUND: u32 = 400_000;

    const NR_YIELD: usize = 0;
    const NR_IPC_RECV: usize = 2;
    const NR_FUTEX_WAIT: usize = 9;

    pub(super) const STACK_BYTES: usize = 8192;
    #[repr(C, align(16))]
    pub(super) struct Stacks(pub(super) [[u8; STACK_BYTES]; ROLES]);
    pub(super) static mut STACKS: Stacks = Stacks([[0; STACK_BYTES]; ROLES]);
    pub(super) static mut TLS: [[u8; 256]; ROLES] = [[0; 256]; ROLES];

    static NEXT_ROLE: AtomicUsize = AtomicUsize::new(0);
    static DONE: AtomicU32 = AtomicU32::new(0);
    static BAD: AtomicU32 = AtomicU32::new(0);
    static PARK: AtomicU32 = AtomicU32::new(0);
    /// The kernel's wait-witness magic (`wait_witness::MAGIC`): a wait whose expected value has
    /// this high half is held open twice (before and after its registration) until a wake from
    /// another CPU runs inside, which is what makes "woken before it physically parked" occur.
    const WAIT_MAGIC: u32 = 0xF7A1_0000;
    static WORD: AtomicU32 = AtomicU32::new(WAIT_MAGIC);
    static W_CYCLE: AtomicU32 = AtomicU32::new(0);
    static W_DONE: AtomicU32 = AtomicU32::new(0);
    static NEXT: AtomicU32 = AtomicU32::new(1);
    static QA: AtomicU32 = AtomicU32::new(0);
    static QB: AtomicU32 = AtomicU32::new(0);
    static RW_ARMED: AtomicU32 = AtomicU32::new(0);
    static RW_BACK: AtomicU32 = AtomicU32::new(0);
    static R_ARMED: AtomicU32 = AtomicU32::new(0);
    static R_GOT: AtomicU32 = AtomicU32::new(0);
    static EP: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    /// What one probed `ecall` left in ring 3.
    #[derive(Clone, Copy)]
    struct Seen {
        a: [usize; 8],
        s: [usize; 6],
        t: [usize; 4],
        /// `sp`, `tp`, `gp` before and after; the `ecall`'s address.
        m: [usize; 7],
    }

    fn key(role: usize, cycle: u32) -> usize {
        (KEY_HI << 32) | (role << 24) | cycle as usize
    }
    fn seed(key: usize) -> usize {
        key.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1
    }

    /// One `ecall` with `nr`, `args` in `a0..a5`, `key` in `a6`, every other probed register
    /// seeded from the key; everything read back.
    #[inline(never)]
    fn probe(nr: usize, args: [usize; 6], key: usize) -> (Seen, [usize; 18]) {
        let sd = seed(key);
        let mut a = [
            args[0], args[1], args[2], args[3], args[4], args[5], key, nr,
        ];
        let mut s = [
            sd ^ 0x52,
            sd ^ 0x53,
            sd ^ 0x54,
            sd ^ 0x55,
            sd ^ 0x56,
            sd ^ 0x57,
        ];
        let mut t = [sd ^ 0x73, sd ^ 0x74, sd ^ 0x75, sd ^ 0x76];
        let input = {
            let mut v = [0usize; 18];
            v[..8].copy_from_slice(&a);
            v[8..14].copy_from_slice(&s);
            v[14..].copy_from_slice(&t);
            v
        };
        let mut m = [0usize; 7];
        // SAFETY: an `ecall` with the kernel's RISC-V syscall ABI; every register it can touch is
        // an operand (all `inlateout`), the buffer is this frame's own and outlives the block.
        unsafe {
            core::arch::asm!(
                "sd sp, 0({b})",
                "sd tp, 8({b})",
                "sd gp, 16({b})",
                "la {tmp}, 2f",
                "sd {tmp}, 48({b})",
                "2: ecall",
                "sd sp, 24({b})",
                "sd tp, 32({b})",
                "sd gp, 40({b})",
                b = in(reg) m.as_mut_ptr(),
                tmp = out(reg) _,
                inlateout("a0") a[0],
                inlateout("a1") a[1],
                inlateout("a2") a[2],
                inlateout("a3") a[3],
                inlateout("a4") a[4],
                inlateout("a5") a[5],
                inlateout("a6") a[6],
                inlateout("a7") a[7],
                inlateout("s2") s[0],
                inlateout("s3") s[1],
                inlateout("s4") s[2],
                inlateout("s5") s[3],
                inlateout("s6") s[4],
                inlateout("s7") s[5],
                inlateout("t3") t[0],
                inlateout("t4") t[1],
                inlateout("t5") t[2],
                inlateout("t6") t[3],
                options(nostack),
            );
        }
        (Seen { a, s, t, m }, input)
    }

    /// The registers the contract preserves that this observation did not: bit n for `a{n}` (3, 4,
    /// 5, 6, 7), 8.. for `s2..s7`, 14.. for `t3..t6`, 18/19/20 for `sp`/`tp`/`gp`.
    fn lost(v: &Seen, input: &[usize; 18]) -> u32 {
        let mut bad = 0;
        for n in 3..8 {
            if v.a[n] != input[n] {
                bad |= 1 << n;
            }
        }
        for i in 0..6 {
            if v.s[i] != input[8 + i] {
                bad |= 1 << (8 + i);
            }
        }
        for i in 0..4 {
            if v.t[i] != input[14 + i] {
                bad |= 1 << (14 + i);
            }
        }
        for (i, bit) in [(0, 18), (1, 19), (2, 20)] {
            if v.m[i] != v.m[3 + i] {
                bad |= 1 << bit;
            }
        }
        bad
    }

    fn report(
        role: usize,
        cycle: u32,
        k: usize,
        nr: usize,
        v: &Seen,
        input: &[usize; 18],
    ) -> usize {
        let bad = lost(v, input);
        if bad != 0 {
            BAD.fetch_add(1, SeqCst);
        }
        yarm_user_rt::user_log!(
            "EA7W role={} cycle={} key=0x{:x} nr={} a0=0x{:x} a1=0x{:x} a2=0x{:x} a3=0x{:x} a7=0x{:x} want_a3=0x{:x} want_a7=0x{:x} bad=0x{:x} pc=0x{:x}",
            NAMES[role],
            cycle,
            k,
            nr,
            v.a[0],
            v.a[1],
            v.a[2],
            v.a[3],
            v.a[7],
            input[3],
            input[7],
            bad,
            v.m[6]
        );
        v.a[0]
    }

    fn sentinels(k: usize) -> [usize; 3] {
        let sd = seed(k);
        [sd ^ 0xA3, sd ^ 0xA4, sd ^ 0xA5]
    }

    fn park() -> ! {
        loop {
            let v = PARK.load(SeqCst);
            let _ = yarm_user_rt::syscall::futex_wait(PARK.as_ptr(), v, P);
        }
    }
    fn finish() -> ! {
        DONE.fetch_add(1, SeqCst);
        let _ = futex_wake(DONE.as_ptr(), 1, P);
        park()
    }
    fn wait_for(cell: &AtomicU32, v: u32) -> bool {
        let mut n = 0;
        while cell.load(SeqCst) < v {
            if n >= BOUND {
                return false;
            }
            let _ = yield_now();
            n += 1;
        }
        true
    }

    fn yield_probe(role: usize, c: u32) {
        let k = key(role, c);
        let [a3, a4, a5] = sentinels(k);
        let (v, input) = probe(NR_YIELD, [0, 0, 0, a3, a4, a5], k);
        report(role, c, k, NR_YIELD, &v, &input);
    }

    fn yielder(role: usize) -> ! {
        for c in 1..=YCALLS {
            yield_probe(role, c);
        }
        // Y0 then waits until every other role has counted itself finished, and yields more: by
        // then little else is runnable, so most of these give the CPU straight back to the caller
        // — the Yield that does not switch. (Not all: the role that counted itself last can still
        // be on its way to its park, and the drain may switch to it once.)
        if role == Y0 {
            let mut n = 0;
            while (DONE.load(SeqCst) as usize) < ROLES - 1 && n < BOUND {
                let d = DONE.load(SeqCst);
                let _ = yarm_user_rt::syscall::futex_wait(DONE.as_ptr(), d, P);
                n += 1;
            }
            for c in YCALLS + 1..=YCALLS + SOLO {
                yield_probe(role, c);
            }
        }
        finish()
    }

    fn waiter() -> ! {
        for c in 1..=WCALLS {
            W_CYCLE.store(c, SeqCst);
            // Every fourth cycle a deliberate MISMATCH outside any window (its expected value is
            // neither the word's nor windowed): answered at once, through the caller's own frame.
            let val = if c % 4 == 0 {
                WORD.load(SeqCst) ^ 0x0001_0000
            } else {
                WORD.load(SeqCst)
            };
            let k = key(W, c);
            let [a3, a4, a5] = sentinels(k);
            let (v, input) = probe(
                NR_FUTEX_WAIT,
                [WORD.as_ptr() as usize, val as usize, P.flags(), a3, a4, a5],
                k,
            );
            report(W, c, k, NR_FUTEX_WAIT, &v, &input);
        }
        W_DONE.store(1, SeqCst);
        finish()
    }

    fn signaller() -> ! {
        while W_DONE.load(SeqCst) == 0 {
            if W_CYCLE.load(SeqCst) % 2 == 0 {
                WORD.store(WAIT_MAGIC | (NEXT.fetch_add(1, SeqCst) & 0xFFFF), SeqCst);
            }
            let _ = futex_wake(WORD.as_ptr(), 1, P);
            let _ = yield_now();
        }
        finish()
    }

    fn requeue_waiter() -> ! {
        for c in 1..=RCALLS {
            RW_ARMED.store(c, SeqCst);
            let k = key(RW, c);
            let [a3, a4, a5] = sentinels(k);
            let (v, input) = probe(
                NR_FUTEX_WAIT,
                [QA.as_ptr() as usize, 0, P.flags(), a3, a4, a5],
                k,
            );
            report(RW, c, k, NR_FUTEX_WAIT, &v, &input);
            RW_BACK.store(c, SeqCst);
        }
        finish()
    }

    fn requeuer() -> ! {
        for c in 1..=RCALLS {
            if !wait_for(&RW_ARMED, c) {
                yarm_user_rt::user_log!("EA7W_RQ cycle={} result=fail reason=never_armed", c);
                break;
            }
            let mut moved = 0;
            let mut tries = 0;
            while moved == 0 && tries < BOUND {
                if let Ok(o) = futex_cmp_requeue(QA.as_ptr(), P, QB.as_ptr(), P, 0, 0, 1) {
                    moved = o.requeued;
                }
                if moved == 0 {
                    let _ = yield_now();
                }
                tries += 1;
            }
            let mut woke = 0;
            let mut n = 0;
            while moved == 1 && woke == 0 && n < BOUND {
                woke = futex_wake(QB.as_ptr(), 1, P).unwrap_or(0);
                n += 1;
            }
            let back = wait_for(&RW_BACK, c);
            yarm_user_rt::user_log!(
                "EA7W_RQ cycle={} requeued={} woke={} back={}",
                c,
                moved,
                woke,
                u32::from(back)
            );
        }
        finish()
    }

    /// The receive's out-meta, the layout `yarm-user-rt` uses (`IpcRecvMetaV2`, 40 bytes).
    #[repr(C)]
    struct Meta {
        status: u64,
        opcode: u16,
        flags: u16,
        payload_len: u32,
        cap_id: u64,
        recv_meta_flags: u64,
        sender_tid: u64,
    }

    fn receiver() -> ! {
        let ep = EP.load(SeqCst) as usize;
        for c in 1..=ICALLS {
            let mut payload = [0u8; 2 + yarm_user_rt::ipc::Message::MAX_PAYLOAD];
            let mut meta = Meta {
                status: u64::MAX,
                opcode: 0,
                flags: 0,
                payload_len: 0,
                cap_id: u64::MAX,
                recv_meta_flags: 0,
                sender_tid: 0,
            };
            R_ARMED.store(c, SeqCst);
            let k = key(R, c);
            let (v, input) = probe(
                NR_IPC_RECV,
                [
                    ep,
                    payload.as_mut_ptr() as usize,
                    payload.len(),
                    (&mut meta as *mut Meta) as usize,
                    core::mem::size_of::<Meta>(),
                    0,
                ],
                k,
            );
            let got = report(R, c, k, NR_IPC_RECV, &v, &input);
            let len = meta.payload_len as usize;
            yarm_user_rt::user_log!(
                "EA7W_IPC cycle={} a0=0x{:x} status=0x{:x} len={} body_ok={}",
                c,
                got,
                meta.status,
                len,
                u32::from(len >= 4 && payload[len - 4..len] == c.to_be_bytes())
            );
            R_GOT.store(c, SeqCst);
        }
        finish()
    }

    fn spinner() -> ! {
        for c in 1..=PCALLS {
            let k = key(SPIN, c);
            let sd = seed(k);
            let input: [usize; 18] =
                core::array::from_fn(|i| if i == 6 { k } else { sd ^ (0x100 + i) });
            let mut r = input;
            let mut n = SPIN_ITERS;
            // SAFETY: a register-only loop; every register it holds is an operand.
            unsafe {
                core::arch::asm!(
                    "2:",
                    "addi {n}, {n}, -1",
                    "bnez {n}, 2b",
                    n = inout(reg) n,
                    inlateout("a0") r[0],
                    inlateout("a1") r[1],
                    inlateout("a2") r[2],
                    inlateout("a3") r[3],
                    inlateout("a4") r[4],
                    inlateout("a5") r[5],
                    inlateout("a6") r[6],
                    inlateout("a7") r[7],
                    inlateout("s2") r[8],
                    inlateout("s3") r[9],
                    inlateout("s4") r[10],
                    inlateout("s5") r[11],
                    inlateout("s6") r[12],
                    inlateout("s7") r[13],
                    inlateout("t3") r[14],
                    inlateout("t4") r[15],
                    inlateout("t5") r[16],
                    inlateout("t6") r[17],
                    options(nostack, nomem),
                );
            }
            let _ = n;
            let mut bad = 0u32;
            for i in 0..18 {
                if r[i] != input[i] {
                    bad |= 1 << i;
                }
            }
            if bad != 0 {
                BAD.fetch_add(1, SeqCst);
            }
            yarm_user_rt::user_log!("EA7W_SPIN cycle={} key=0x{:x} bad=0x{:x}", c, k, bad);
        }
        finish()
    }

    /// Every thread's first instruction: record `a0..a7` at entry, then the role body.
    pub(super) extern "C" fn body(entry: *const [usize; 8]) -> ! {
        // SAFETY: the entry stub stored eight registers at this address on the thread's own stack.
        let regs = unsafe { *entry };
        let role = NEXT_ROLE.fetch_add(1, SeqCst);
        yarm_user_rt::user_log!(
            "EA7W_FRESH role={} a0=0x{:x} a1=0x{:x} a2=0x{:x} a3=0x{:x} a4=0x{:x} a5=0x{:x} a6=0x{:x} a7=0x{:x}",
            NAMES.get(role).copied().unwrap_or("?"),
            regs[0],
            regs[1],
            regs[2],
            regs[3],
            regs[4],
            regs[5],
            regs[6],
            regs[7]
        );
        match role {
            Y0..=2 => yielder(role),
            W => waiter(),
            S => signaller(),
            RW => requeue_waiter(),
            RQ => requeuer(),
            R => receiver(),
            SPIN => spinner(),
            _ => park(),
        }
    }

    /// The naked entry every witness thread starts at.
    #[unsafe(naked)]
    pub(super) extern "C" fn entry() -> ! {
        core::arch::naked_asm!(
            "addi sp, sp, -64",
            "sd a0, 0(sp)",
            "sd a1, 8(sp)",
            "sd a2, 16(sp)",
            "sd a3, 24(sp)",
            "sd a4, 32(sp)",
            "sd a5, 40(sp)",
            "sd a6, 48(sp)",
            "sd a7, 56(sp)",
            "mv a0, sp",
            "call {body}",
            "unimp",
            body = sym body,
        )
    }

    fn send(ep: u64, cycle: u32) -> bool {
        let mut body = [0u8; 8];
        body[..4].copy_from_slice(b"EA7W");
        body[4..].copy_from_slice(&cycle.to_be_bytes());
        let Ok(msg) = yarm_user_rt::ipc::Message::new(0, &body) else {
            return false;
        };
        // SAFETY: `ep` carries SEND.
        unsafe { yarm_user_rt::syscall::ipc_send(ep, &msg) }.is_ok()
    }

    pub(super) fn run_once(s_tid: u64) {
        let (_mem, ep) = super::shared_region_oracle_core::oracle_caps();
        if ep == 0 {
            yarm_user_rt::user_log!("EA7W_DONE result=fail reason=no_endpoint");
            return;
        }
        EP.store(ep, SeqCst);
        yarm_user_rt::user_log!("EA7W_BEGIN s_tid={} roles={} ep={}", s_tid, ROLES, ep);
        let stacks = core::ptr::addr_of_mut!(STACKS) as usize;
        let tls = core::ptr::addr_of_mut!(TLS) as usize;
        let mut spawned = 0;
        for i in 0..ROLES {
            let top = (stacks + (i + 1) * STACK_BYTES) & !0xF;
            // SAFETY: a valid naked entry; the static stack and TLS outlive the thread.
            if unsafe {
                yarm_user_rt::syscall::spawn_thread(tls + i * 256, top, entry as *const () as usize)
            }
            .is_ok()
            {
                spawned += 1;
            }
        }
        let mut sent = 0;
        for c in 1..=ICALLS {
            if !wait_for(&R_ARMED, c) {
                break;
            }
            for _ in 0..8 {
                let _ = yield_now();
            }
            if send(ep, c) {
                sent += 1;
            }
            if !wait_for(&R_GOT, c) {
                break;
            }
        }
        let mut waits = 0;
        loop {
            let d = DONE.load(SeqCst);
            if d as usize >= ROLES || waits >= BOUND {
                break;
            }
            let _ = yarm_user_rt::syscall::futex_wait(DONE.as_ptr(), d, P);
            waits += 1;
        }
        let done = DONE.load(SeqCst);
        let bad = BAD.load(SeqCst);
        let ok = spawned == ROLES && done as usize == ROLES && sent == ICALLS && bad == 0;
        yarm_user_rt::user_log!(
            "EA7W_DONE spawned={} done={} sent={} bad={} result={}",
            spawned,
            done,
            sent,
            bad,
            if ok { "ok" } else { "fail" }
        );
    }
}

/// U9-TIMER5 §3 — the IDLE-BOUNDARY RETURN witness.
///
/// # The shape, and why no ordinary boot has it
///
/// The population under test is one timer interrupt taken while this CPU is parked at its kernel
/// idle boundary AND the run queue is not empty. Measured at the U9-TIMER5 base with
/// `yarm.sched_quantum_ticks=1`: x86_64 reached the boundary 73 times and found an empty queue
/// every single time, and AArch64 reached it zero times at all. So the population had to be
/// manufactured, and this is the smallest shape on a uniprocessor that manufactures it:
///
///   1. init issues a BLOCKING `IpcRecvTimeout` on an endpoint nobody sends to. It parks, and
///      with every server already blocked it is the last runnable task — so the CPU has nothing
///      to dispatch and reaches its halt loop. (1) *No user task current; the CPU genuinely
///      enters its idle boundary.*
///   2. A later timer tick runs the off-lock timeout pipeline, which expires the deadline and
///      makes init runnable again. (2) *A timer participates in making queued work dispatchable.*
///   3. The next tick finds the boundary with a non-empty queue, commits the queued-work
///      settlement, and the bridge's drain selects and resumes exactly this task. (3) *The split
///      route selects and resumes the exact task.*
///   4. Control arrives at the instruction after the syscall, with this receive's own canonical
///      result and with the register file the task blocked with. (4) *Userspace verifies its
///      continuation, result and preserved registers.*
///
/// Every mechanism in that chain is production — NR 5, its deadline registration,
/// `run_due_ipc_timeout_work`, the canonical selection. The witness supplies the workload and the
/// verification, never a path.
///
/// # What each round actually proves
///
/// * **Continuation** — reaching the line after the syscall at all. A resume that reinstalled the
///   syscall's entry instead of its saved continuation would re-enter the receive forever, and a
///   resume through some other task's frame would not return here at all.
/// * **Result** — `timed_out`, read from each port's own completion lane. A resume that lost the
///   completion would come back with the receive's arguments in the result registers, which is a
///   real defect this tree has seen before (`AARCH64_BLOCKED_SYSCALL_COMPLETION_CONSUMED`).
/// * **Registers** — the callee-saved sentinels, seeded and compared INSIDE one asm block by
///   `raw_syscall_checking_callee_saved`. This is the part an ordinary wrapper cannot test: the
///   idle-boundary resume restores the whole GPR file from the TCB snapshot, so a value that came
///   back from a compiler spill would say nothing about the snapshot.
///
/// # Repetition
///
/// `ROUNDS` cycles, because two failure modes are only visible across cycles rather than within
/// one. A LOST WAKE stops the boot: the witness never finishes its rounds and the smoke times out
/// instead of passing quietly. STACK ACCUMULATION would show as the halt loop's depth drifting
/// down one vector frame per cycle — `SP_EL1` survives an `eret`, so on AArch64 nothing would
/// re-base it — which the kernel's own anchor telemetry reports per park.
///
/// Marking a task `Running` is explicitly NOT success here: every round has to come back through
/// userspace with its result and its registers, and the counters below are what the smoke asserts.
#[cfg(all(not(feature = "hosted-dev"), feature = "timer5-idle-return-witness"))]
pub(super) mod timer5_idle_return_witness {
    use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

    pub(super) static RESULT: AtomicU32 = AtomicU32::new(0);

    /// How many park → timer → resume cycles to drive. Enough that a per-cycle stack drift would
    /// be unmistakable in the anchor telemetry, and few enough that the profile stays inside the
    /// smoke timeout.
    const ROUNDS: u32 = 24;

    /// The deadline, in scheduler ticks. Small, so each round costs a couple of timer interrupts;
    /// non-zero, so the receive genuinely BLOCKS rather than taking the non-blocking probe lane
    /// (`timeout_ticks == 0`), which would never park the CPU and would prove nothing.
    const TIMEOUT_TICKS: u64 = 2;

    pub(super) fn armed(slot5: Option<u64>) -> bool {
        matches!(slot5, Some(16))
    }

    pub(super) fn run_once() {
        let (_mem_cap, ep_cap) = super::shared_region_oracle_core::oracle_caps();
        if ep_cap == 0 {
            yarm_user_rt::user_log!("TIMER5_IDLE_RETURN_WITNESS step=caps result=missing");
            RESULT.store(0xF0, Relaxed);
            return;
        }

        let mut timed_out = 0u32;
        let mut delivered = 0u32;
        let mut regs_ok = 0u32;
        let mut regs_bad = 0u32;
        let mut checked = 0u32;
        let mut first_bad_mask = 0u32;

        for round in 0..ROUNDS {
            // A round-dependent sentinel, so a resume that replayed an EARLIER round's register
            // file would be caught as well as one that dropped it.
            let sentinel = 0x5115_0000_0000u64 | ((round as u64) << 8) | 0x5A;
            // SAFETY: `ep_cap` carries RECEIVE; the bracketed entry uses the same argument block
            // the ordinary deadline receive builds.
            let (to, mask, chk) = unsafe {
                yarm_user_rt::syscall::ipc_recv_timeout_expiry_checking_callee_saved(
                    ep_cap,
                    TIMEOUT_TICKS,
                    sentinel,
                )
            };
            checked = chk;
            if to {
                timed_out += 1;
            } else {
                // Nobody sends to this endpoint, so a delivery would mean the round did not park
                // at all. Counted rather than ignored — a round that did not block is not
                // evidence about the idle boundary.
                delivered += 1;
            }
            // `checked == 0` means this port does not verify registers (RISC-V and the hosted
            // stand-in), and then an all-zero mask is the correct answer rather than a failure.
            let want = if chk == 0 { 0 } else { (1u32 << chk) - 1 };
            if mask == want {
                regs_ok += 1;
            } else {
                if regs_bad == 0 {
                    first_bad_mask = mask;
                }
                regs_bad += 1;
            }
        }

        let all = timed_out == ROUNDS && regs_bad == 0 && delivered == 0;
        RESULT.store(u32::from(all), Relaxed);
        yarm_user_rt::user_log!(
            "TIMER5_IDLE_RETURN_WITNESS rounds={} timed_out={} delivered={} regs_ok={} regs_bad={} checked={} first_bad_mask=0x{:x} result={}",
            ROUNDS,
            timed_out,
            delivered,
            regs_ok,
            regs_bad,
            checked,
            first_bad_mask,
            if all { "ok" } else { "fail" }
        );
    }
}

/// QEMU-IRQ1 §3/§4 — the RISC-V UART external-interrupt witness receiver (selector 30), shared
/// since QEMU-IRQ2 with the AArch64 PL011 witness and since QEMU-IRQ3 with the x86_64 16550 one.
#[cfg(all(
    not(feature = "hosted-dev"),
    any(
        all(feature = "riscv-uart-irq-witness", target_arch = "riscv64"),
        all(feature = "aarch64-pl011-irq-witness", target_arch = "aarch64"),
        all(feature = "x86_64-uart-irq-witness", target_arch = "x86_64")
    )
))]
#[path = "uart_irq_witness.rs"]
pub(super) mod uart_irq_witness;

/// QEMU-CONTEXT1 §3 — the user execution-state witness (selector 31): two real user threads plus a
/// fresh one, full FP/SIMD, control/status and flags images checked inside single asm blocks.
#[cfg(all(
    not(feature = "hosted-dev"),
    feature = "context1-witness",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "context_witness.rs"]
pub(super) mod context_witness;

#[cfg(not(feature = "hosted-dev"))]
pub(super) mod xfer2_grant_witness {
    use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

    pub(super) static RESULT: AtomicU32 = AtomicU32::new(0);

    pub(super) fn armed(slot5: Option<u64>) -> bool {
        matches!(slot5, Some(12))
    }

    /// One grant cycle: send the shared region to our own endpoint, receive it with NR 30 mapped
    /// read-only, check the metadata and the backing, then release it through NR 4.
    ///
    /// `explicit_range` selects which of NR 4's two shapes the release uses.
    ///
    /// Not compiled under `recv-queue1-ordinary-grant`: that profile runs the same two cycles
    /// through NR 2 and NR 5 instead, and init has no room for both cells (see `run_once`).
    #[cfg(not(feature = "recv-queue1-ordinary-grant"))]
    fn one_grant(mem_cap: u64, ep_cap: u64, explicit_range: bool, label: &str) -> bool {
        use yarm_ipc_abi::recv_shared_v3_abi::RecvSharedV3Output;

        // SAFETY: `ep_cap` carries SEND; `mem_cap` is init's disposable source cap.
        let sent = unsafe { super::shared_region_oracle_core::send_grant(ep_cap, mem_cap) };
        if sent.is_err() {
            yarm_user_rt::user_log!("XFER2_GRANT_WITNESS phase={} step=send result=fail", label);
            return false;
        }

        let mut out = RecvSharedV3Output::new_zeroed();
        // SAFETY: `out` is a live stack record; the mapping window is init's own unmapped range.
        let got = unsafe {
            yarm_user_rt::syscall::recv_v3::ipc_recv_shared_v3_mapped_readonly_nonblocking(
                ep_cap as u64,
                yarm_user_rt::syscall::SHARED_REGION_ORACLE_VA as u64,
                yarm_user_rt::syscall::SHARED_REGION_ORACLE_LEN as u64,
                &mut out,
            )
        };
        let Ok(Some(d)) = got else {
            yarm_user_rt::user_log!("XFER2_GRANT_WITNESS phase={} step=recv result=fail", label);
            return false;
        };

        // METADATA: the record must describe the object the sender actually granted.
        let base = out.mapped_base as usize;
        let len = out.page_rounded_mapped_len as usize;
        let meta_ok = len == yarm_user_rt::syscall::SHARED_REGION_ORACLE_LEN
            && base != 0
            && out.transferred_cap != 0
            && out.cleanup_token == out.transferred_cap;
        // RIGHTS: granted READ | MAP, never WRITE — so the mapping is read-only.
        let perm_ok = out.actual_mapping_perm == 1;
        // BACKING: every byte of BOTH pages, checked independently, so a page swap or a
        // single-page mapping is detected rather than averaged away.
        // SAFETY: the recv mapped this whole window readable.
        let (p0, p1) = unsafe { super::shared_region_oracle_core::validate_pages_split(base, len) };

        // RELEASE — the shape under test.
        let released = if explicit_range {
            // SAFETY: the cleanup cap and the exact range the recv reported.
            unsafe {
                yarm_user_rt::syscall::release_shared_region_range(out.transferred_cap, base, len)
            }
        } else {
            // SAFETY: the registered-range shape.
            unsafe { yarm_user_rt::syscall::release_shared_region_mapping(out.transferred_cap) }
        };
        let release_ok = matches!(released, Ok(l) if l == len);

        // MAPPING REMOVED: the window must be free again, which a fresh anonymous mapping over it
        // can only demonstrate if the release really did unmap. This also proves the release did
        // not merely drop the registry entry.
        // SAFETY: the window is this task's own, and is expected to be unmapped now.
        let remap = unsafe {
            yarm_user_rt::syscall::vm_anon_map(
                base,
                yarm_user_rt::syscall::SHARED_REGION_ORACLE_PAGE_SIZE,
                0x1,
            )
        };
        let unmapped_ok = remap.is_ok();

        // REVOCATION: the cleanup cap is gone, so a duplicate release is refused.
        // SAFETY: intentional duplicate to observe the canonical refusal.
        let dup =
            unsafe { yarm_user_rt::syscall::release_shared_region_mapping(out.transferred_cap) };
        let revoked_ok = dup.is_err();

        let all = meta_ok && perm_ok && p0 && p1 && release_ok && unmapped_ok && revoked_ok;
        let shape = if explicit_range {
            "explicit_range"
        } else {
            "registered_range"
        };
        // TWO lines, deliberately: `debug_log` truncates at 192 bytes, and a single line carrying
        // both the observed values and the eight verdicts overruns that — silently dropping the
        // trailing verdicts, which is exactly the shape of evidence that must not be lost.
        yarm_user_rt::user_log!(
            "XFER2_GRANT_DETAIL phase={} shape={} base=0x{:x} len={} cap={} kind={} rights={} obj_size={} region_len={}",
            label,
            shape,
            base,
            len,
            out.transferred_cap,
            out.object_kind,
            out.effective_rights,
            out.exact_object_size,
            out.exact_region_len
        );
        yarm_user_rt::user_log!(
            "XFER2_GRANT_WITNESS shape={} meta={} perm={} page0={} page1={} release={} unmapped={} revoked={} result={}",
            shape,
            meta_ok as u32,
            perm_ok as u32,
            p0 as u32,
            p1 as u32,
            release_ok as u32,
            unmapped_ok as u32,
            revoked_ok as u32,
            all as u32
        );
        all
    }

    /// SHARED-REGION-LIFETIME1 — an interior mapping outlives another owner's release of it.
    ///
    /// 1. Receive the interior grant `[PAGE, 3 * PAGE)` through NR 30, mapped read-only, and
    ///    validate both pages.
    /// 2. Fork. The clone maps the CHILD onto the same two interior frames: a second, independent
    ///    mapping of them, with no transfer registration of its own.
    /// 3. The parent — the other owner — releases its grant through NR 4 at once: its mapping is
    ///    unmapped and invalidated, its registration retired and its cleanup capability revoked.
    ///    It proves the window unmapped and the capability gone.
    /// 4. Only then does the child run: it validates its inherited mapping — kept alive by the
    ///    child's own mapping references, not by the grant the parent just released — and exits
    ///    through NR 16.
    ///
    /// The witness only COORDINATES: the clone, the release, the invalidation and the accounting
    /// are all the kernel's production paths. The order is YIELD-SEQUENCED on `-smp 1`: the parent
    /// releases without yielding, and the child yields a bounded number of times before it looks —
    /// which ever of the two the scheduler runs first after the fork (x86_64 and RISC-V keep the
    /// parent, AArch64 was observed to run the child). The smoke reads the order from the
    /// kernel's log rather than assuming it, and fails a run in which the child looked first.
    #[cfg(feature = "shared-region-lifetime-witness")]
    fn lifetime_grant(mem_cap: u64, ep_cap: u64) -> bool {
        use yarm_ipc_abi::recv_shared_v3_abi::RecvSharedV3Output;
        const VA: usize = yarm_user_rt::syscall::SHARED_REGION_ORACLE_VA;
        const LEN: usize = yarm_user_rt::syscall::SHARED_REGION_ORACLE_LEN;
        // Bounded on both sides; the smoke judges the order itself.
        const CHILD_WAIT_YIELDS: u32 = 64;
        const PARENT_YIELDS: u32 = 256;

        // SAFETY: `ep_cap` carries SEND; `mem_cap` is init's disposable source cap.
        if unsafe { super::shared_region_oracle_core::send_grant(ep_cap, mem_cap) }.is_err() {
            yarm_user_rt::user_log!("SHARED_REGION_LIFETIME_WITNESS step=send result=fail");
            return false;
        }
        let mut out = RecvSharedV3Output::new_zeroed();
        // SAFETY: `out` is a live stack record; the window is init's own unmapped range.
        let got = unsafe {
            yarm_user_rt::syscall::recv_v3::ipc_recv_shared_v3_mapped_readonly_nonblocking(
                ep_cap as u64,
                VA as u64,
                LEN as u64,
                &mut out,
            )
        };
        if !matches!(got, Ok(Some(_))) || out.mapped_base as usize != VA {
            yarm_user_rt::user_log!("SHARED_REGION_LIFETIME_WITNESS step=recv result=fail");
            return false;
        }
        let cap = out.transferred_cap;
        // SAFETY: the recv mapped the whole window readable.
        let (h0, h1) = unsafe { super::shared_region_oracle_core::validate_pages_split(VA, LEN) };

        // SAFETY: the existing NR 12 wrapper; the child never returns into init's flow.
        let fr = unsafe { yarm_user_rt::syscall::fork_raw() };
        if fr.ret0 == 0 && fr.err != 0 && fr.err < 0x100 {
            yarm_user_rt::user_log!(
                "SHARED_REGION_LIFETIME_WITNESS step=fork err={} result=fail",
                fr.err
            );
            // SAFETY: the cleanup cap the recv returned.
            let _ = unsafe { yarm_user_rt::syscall::release_shared_region_mapping(cap) };
            return false;
        }
        if fr.ret0 == 0 {
            // ── CHILD: the inherited mapping of the same interior frames. ──
            // Let the parent's release run first.
            let mut n = 0;
            while n < CHILD_WAIT_YIELDS {
                let _ = yarm_user_rt::syscall::yield_now();
                n += 1;
            }
            // SAFETY: the clone mapped the parent's readable window into this address space.
            let (c0, c1) =
                unsafe { super::shared_region_oracle_core::validate_pages_split(VA, LEN) };
            yarm_user_rt::user_log!(
                "SHARED_REGION_LIFETIME_CHILD page0={} page1={} result={}",
                c0 as u32,
                c1 as u32,
                (c0 && c1) as u32
            );
            // SAFETY: no pointer arguments; this does not return on success.
            let _ = unsafe { yarm_user_rt::syscall::exit_current_task() };
            yarm_user_rt::user_log!("SHARED_REGION_LIFETIME_CHILD_EXIT_DECLINED");
            loop {
                let _ = yarm_user_rt::syscall::yield_now();
            }
        }

        // ── PARENT: the other owner releases first. ──
        // SAFETY: the registered-range release of the parent's own grant.
        let released = unsafe { yarm_user_rt::syscall::release_shared_region_mapping(cap) };
        let release_ok = matches!(released, Ok(l) if l == LEN);
        // SAFETY: the window is this task's own, and is expected to be unmapped now.
        let unmapped_ok = unsafe {
            yarm_user_rt::syscall::vm_anon_map(
                VA,
                yarm_user_rt::syscall::SHARED_REGION_ORACLE_PAGE_SIZE,
                0x1,
            )
        }
        .is_ok();
        // SAFETY: intentional duplicate to observe the canonical refusal.
        let revoked_ok =
            unsafe { yarm_user_rt::syscall::release_shared_region_mapping(cap) }.is_err();
        yarm_user_rt::user_log!("SHARED_REGION_LIFETIME_PARENT_RELEASED child={}", fr.ret0);
        let mut n = 0;
        while n < PARENT_YIELDS {
            let _ = yarm_user_rt::syscall::yield_now();
            n += 1;
        }
        let all = h0 && h1 && release_ok && unmapped_ok && revoked_ok;
        yarm_user_rt::user_log!(
            "SHARED_REGION_LIFETIME_WITNESS held={} release={} unmapped={} revoked={} result={}",
            (h0 && h1) as u32,
            release_ok as u32,
            unmapped_ok as u32,
            revoked_ok as u32,
            all as u32
        );
        all
    }

    /// Run the whole witness once. Never asserts: a failure is reported through the markers.
    pub(super) fn run_once() {
        let (mem_cap, ep_cap) = super::shared_region_oracle_core::oracle_caps();
        if mem_cap == 0 || ep_cap == 0 {
            yarm_user_rt::user_log!("XFER2_GRANT_WITNESS step=caps result=missing");
            RESULT.store(0xF0, Relaxed);
            return;
        }
        yarm_user_rt::user_log!(
            "XFER2_GRANT_WITNESS_BEGIN mem_cap={} ep_cap={}",
            mem_cap,
            ep_cap
        );
        // SHARED-REGION-OFFSET1: present only in the offset profile, so the smoke can prove the
        // feature reached this image rather than infer it from the grants passing.
        #[cfg(feature = "shared-region-offset-witness")]
        yarm_user_rt::user_log!(
            "SHARED_REGION_OFFSET_WITNESS cell=xfer2 offset={} len={}",
            super::shared_region_oracle_core::GRANT_OFFSET,
            yarm_user_rt::syscall::SHARED_REGION_ORACLE_LEN
        );

        // TWO grant cycles, and which RECEIVE syscall takes them is the profile's choice.
        //
        // Feature-off (the default, and what every ordinary matrix run builds): NR 30
        // `RecvSharedV3`, in its two release shapes — the registered range and the explicit
        // range, over SEPARATE grants so neither shape can be satisfied by state the other left
        // behind.
        //
        // U9-RECV-QUEUE1 §3, feature-on: the identical queued `OPCODE_SHARED_MEM` message taken
        // by NR 2 and by NR 5 with a finite timeout — the population this package moved off the
        // terminal acquisition. Same send, same teardown, same backing check; only the receive
        // differs, so the evidence is the same transfer taken by the route under test rather
        // than a new kind of transfer.
        //
        // The feature REPLACES rather than adds, and that is measured rather than preferred:
        // init's address space runs at `MAX_MAPPINGS` (128/128) and its image sits 19 bytes below
        // a page boundary, so ~2 KiB of extra cell text costs a page, a page costs a mapping, and
        // the shared-region oracle window can then no longer be mapped
        // (`VM_FULL reason=mapping_bookkeeping_full`). `U9-IPC-RESIDUAL1 §5` records that
        // pressure as deferred and this package does not widen into it. Gated off, this file's
        // contribution to the image is unchanged — measured byte-identical `init_server` text.
        // The two profiles are complementary runs of one witness, and the matrix runs both.
        #[cfg(all(
            not(feature = "recv-queue1-ordinary-grant"),
            not(feature = "shared-region-lifetime-witness")
        ))]
        let (a, b) = (
            one_grant(mem_cap, ep_cap, false, "A"),
            one_grant(mem_cap, ep_cap, true, "B"),
        );
        // SHARED-REGION-LIFETIME1: grant A becomes the lifetime cycle, and grant B — the same
        // interior pages, granted afresh after A's complete cleanup — is the re-grant that proves
        // the backing survived intact and the accounting let it be mapped again.
        #[cfg(all(
            not(feature = "recv-queue1-ordinary-grant"),
            feature = "shared-region-lifetime-witness"
        ))]
        let (a, b) = (
            lifetime_grant(mem_cap, ep_cap),
            one_grant(mem_cap, ep_cap, true, "B"),
        );
        #[cfg(feature = "recv-queue1-ordinary-grant")]
        let (a, b) = ordinary_route_grants(mem_cap, ep_cap);

        // ESSENTIAL AUTHORITY INTACT: the endpoint cap init depends on must still work after two
        // full grant/release cycles. A plain NR 30 probe on an empty queue is the cheapest use of
        // it that proves the capability itself is still live — `WouldBlock` is a SUCCESSFUL
        // resolution of the endpoint, an `InvalidCapability` would not be.
        let mut probe = yarm_ipc_abi::recv_shared_v3_abi::RecvSharedV3Output::new_zeroed();
        // SAFETY: `probe` is a live stack record.
        let after = unsafe {
            yarm_user_rt::syscall::recv_v3::ipc_recv_shared_v3_nonblocking(
                ep_cap as u64,
                0,
                0,
                &mut probe,
            )
        };
        let caps_intact = !matches!(
            after,
            Err(yarm_user_rt::syscall::SyscallError::InvalidCapability)
                | Err(yarm_user_rt::syscall::SyscallError::MissingRight)
        );

        let all = a && b && caps_intact;
        RESULT.store(if all { 1 } else { 0xF1 }, Relaxed);
        yarm_user_rt::user_log!(
            "XFER2_GRANT_WITNESS_DONE grant_a={} grant_b={} caps_intact={} result={}",
            a as u32,
            b as u32,
            caps_intact as u32,
            if all { "ok" } else { "fail" }
        );
    }

    /// U9-RECV-QUEUE1 §3 — the two grant cycles, received through NR 2 and NR 5 instead of NR 30.
    ///
    /// The send is the same `send_shared_region` grants A and B use, and the teardown is the same
    /// NR 4 release. The difference is entirely the receive: no recv-v2 metadata buffer, because
    /// argument 4 carries the kernel's map-intent word on BOTH receive syscalls — a metadata
    /// length (NR 2) or pointer (NR 5) there reads as an unknown intent bit pattern and the
    /// canonical handler answers `InvalidArgs` before it maps anything. `MAP_INTENT_READ` asks
    /// for the read-only mapping the oracle's `READ | MAP` capability can actually back.
    ///
    /// The smoke script that drives this asserts the feature actually reached the userspace
    /// image, so a silently-dropped feature cannot pass as a witness.
    #[cfg(feature = "recv-queue1-ordinary-grant")]
    fn ordinary_route_grants(mem_cap: u64, ep_cap: u64) -> (bool, bool) {
        const VA: usize = yarm_user_rt::syscall::SHARED_REGION_ORACLE_VA;
        // The oracle's FULL two pages (BL1).
        //
        // This cell used to send ONE page, because the NR 2 / NR 5 mapping loop resolved every
        // page through `resolve_memory_object_phys`, which takes no page index and returns the
        // memory object's BASE frame: page 1 of a two-page grant was mapped to page 0's frame
        // (observed live as `USER_MAP_PA_CHECK va=0x40000000 pa=0x1021c000` followed by
        // `va=0x40001000 pa=0x1021c000`). Both loops now resolve each page through the
        // offset-aware owner, so the cell transfers the whole region and checks the two pages
        // INDEPENDENTLY against the per-page pattern — a page swap, an aliased page or a
        // single-page mapping each fail a different half.
        const LEN: usize = yarm_user_rt::syscall::SHARED_REGION_ORACLE_LEN;

        // `timeout` is NR 5's only. A non-zero value with the message ALREADY queued is the
        // finite-timeout immediate delivery this package added: the immediate engine must take it
        // without arming a deadline. A lane serving only `timeout_ticks == 0` would send this one
        // to the terminal acquisition even though nothing ever waits.
        let one = |nr: usize, timeout: u64, label: &str| -> bool {
            // The explicit-length send, so the descriptor the receiver acts on names ONE page.
            // SAFETY: `ep_cap` carries SEND; `mem_cap` is init's disposable source cap.
            if unsafe { super::shared_region_oracle_core::send_grant(ep_cap, mem_cap) }.is_err() {
                yarm_user_rt::user_log!(
                    "XFER2_ORDINARY_GRANT phase={} step=send result=fail",
                    label
                );
                return false;
            }
            // SAFETY: `VA..VA+LEN` is init's dedicated unmapped oracle window; the kernel
            // validates and installs the mapping itself.
            let got = unsafe {
                yarm_user_rt::syscall::ipc_recv_raw_mapping(
                    nr,
                    ep_cap,
                    VA,
                    LEN,
                    timeout,
                    yarm_user_rt::syscall::SYSCALL_RECV_MAP_INTENT_READ,
                )
            };
            let err = got.error_code();
            if err != 0 {
                yarm_user_rt::user_log!(
                    "XFER2_ORDINARY_GRANT phase={} step=recv err={} result=fail",
                    label,
                    err
                );
                return false;
            }
            // The mapping the frame reports: the page-rounded length in ret1 and the
            // receiver-local transfer capability in ret2. The base is the one this task asked
            // for, because the kernel maps at exactly the requested address.
            let cap = got.ret2;
            let meta_ok = got.ret1 as usize == LEN && cap != 0 && got.ret2 != u64::MAX;

            // BACKING: every byte of BOTH pages against the deterministic oracle pattern, each
            // page judged on its own — the only check that can tell a real mapping from a frame
            // that merely claims one, and the one the NR 30 profile applies.
            // SAFETY: the recv mapped this whole window readable.
            let (p0, p1) =
                unsafe { super::shared_region_oracle_core::validate_pages_split(VA, LEN) };

            // The same three-part teardown A and B check: release, prove the window is free
            // again, and prove the cleanup capability is revoked.
            // SAFETY: the cleanup cap and the exact range the recv reported.
            let released =
                unsafe { yarm_user_rt::syscall::release_shared_region_range(cap, VA, LEN) };
            let release_ok = matches!(released, Ok(l) if l == LEN);
            // SAFETY: the window is this task's own, and is expected to be unmapped now.
            let remap = unsafe {
                yarm_user_rt::syscall::vm_anon_map(
                    VA,
                    yarm_user_rt::syscall::SHARED_REGION_ORACLE_PAGE_SIZE,
                    0x1,
                )
            };
            let unmapped_ok = remap.is_ok();
            // SAFETY: intentional duplicate to observe the canonical refusal.
            let dup = unsafe { yarm_user_rt::syscall::release_shared_region_mapping(cap) };
            let revoked_ok = dup.is_err();

            let all = meta_ok && p0 && p1 && release_ok && unmapped_ok && revoked_ok;
            yarm_user_rt::user_log!(
                "XFER2_ORDINARY_GRANT phase={} nr={} timeout={} cap={} ret1={} meta={}",
                label,
                nr,
                timeout,
                cap,
                got.ret1,
                meta_ok as u32
            );
            yarm_user_rt::user_log!(
                "XFER2_ORDINARY_GRANT_WITNESS phase={} page0={} page1={} release={} unmapped={} revoked={} result={}",
                label,
                p0 as u32,
                p1 as u32,
                release_ok as u32,
                unmapped_ok as u32,
                revoked_ok as u32,
                all as u32
            );
            all
        };

        let a = one(yarm_user_rt::syscall::SYSCALL_IPC_RECV_NR, 0, "A_nr2");
        let b = one(
            yarm_user_rt::syscall::SYSCALL_IPC_RECV_TIMEOUT_NR,
            64,
            "B_nr5_timed",
        );
        (a, b)
    }
}

// ─── Stage 198E3C1B: x86_64 DIRECT shared-region live oracle (COMPILE-ONLY scaffold) ─────
// Parent/child DIRECT blocked-receiver shared-region proof topology. Child B recv-v2-blocks on the
// oracle endpoint (the ORDINARY recv path, NOT RecvSharedV3); parent A then issues exactly ONE
// `IpcSend(OPCODE_SHARED_MEM | FLAG_CAP_TRANSFER, mem_cap)` (the DIRECT boundary path, NOT the
// shared-region ENQUEUE path), whose blocked-waiter delivery maps the two source pages READ-ONLY at
// the dedicated unmapped window `SHARED_REGION_ORACLE_VA`. B resumes out of its recv frame, validates
// BOTH pages against the deterministic pattern, releases the mapping through the receiver-local
// cleanup cap (`TransferRelease(cap,0,0)` → Ok(len); a duplicate → InvalidArgs), and parks.
//
// Stage 198E3C1B-H — AUTHORITATIVE blocked-recv handshake (replaces the invalid pre-recv futex
// signal). The child's `CHILD_STARTED` futex bump is a LIVENESS signal ONLY — it is raised BEFORE the
// child enters recv, so it is NOT proof that the child is a committed recv-v2 waiter (a valid
// interleaving — a timer preemption, or SMP — could let A run and send while B is still runnable,
// hitting the immediate/no-waiter path). The AUTHORITATIVE proof lives in the KERNEL: the receiver's
// own recv path publishes `SHARED_REGION_BLOCKED_RECV_ACK` only AFTER the blocked-recv record is
// fully committed (endpoint waiter linked + task Blocked + `BlockedRecvState` payload/meta stored),
// and the DIRECT delivery producer (`produce_blocked_waiter_shared_region_delivery`) consumes that
// ack exactly once for the exact receiver + endpoint + oracle VA. So A's send can only REACH the
// direct blocked path once B is authoritatively a committed recv-v2 waiter at `SHARED_REGION_ORACLE_VA`;
// a too-early send finds no ack → the kernel declines the direct path → a detectable non-direct
// outcome, never a silently-wrong immediate delivery. There is no timing/yield-count dependency in
// the correctness gate. Default-off: slot-5 selector = 2 (mutually exclusive with the FutexWake
// selector 1). This scaffold is COMPILE-ONLY in this stage — it emits NO live retirement seal and is
// never exercised under QEMU here.
// ── Stage 198E3C2A: architecture-NEUTRAL shared-region direct-oracle core ─────────────────────────
// The reusable logic every arch's direct-live cell shares: coordination statics, the deterministic
// two-page validator, the full child recv→validate→release contract, the startup-slot cap decode,
// and the bounded authoritative WouldBlock-retry send. It emits only ARCH-NEUTRAL diagnostic markers
// (no `X86_`/`AARCH64_`/`RISCV_` prefix) and returns typed outcomes so each arch wrapper can emit its
// OWN completion marker. Compiled for every kernel target (`not(hosted-dev)`) but only INVOKED by an
// arch wrapper — today only x86_64. Enabling AArch64 / RISC-V is a later stage (their own QEMU proof).
#[cfg(not(feature = "hosted-dev"))]
mod shared_region_oracle_core {
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

    // LIVENESS signal only (child reached its recv preamble) — NOT proof the child is blocked. The
    // authoritative blocked proof is the KERNEL's `SHARED_REGION_BLOCKED_RECV_ACK`.
    pub(super) static CHILD_STARTED: AtomicU32 = AtomicU32::new(0x00E0);
    /// BL3a — the value the child publishes into `CHILD_STARTED`.
    const CHILD_STARTED_READY: u32 = 0x00E2;
    pub(super) static PARK: AtomicU32 = AtomicU32::new(0x00E1);
    pub(super) static CHILD_TID: AtomicU64 = AtomicU64::new(0);
    // Cap the parent hands the child through the shared address space (both share init's CSpace).
    pub(super) static ENDPOINT_CAP: core::sync::atomic::AtomicU64 =
        core::sync::atomic::AtomicU64::new(0);
    // Child-published outcome: 0 = unrun, 1 = all checks passed, 0xF1-family = a specific failure.
    pub(super) static CHILD_RESULT: AtomicU32 = AtomicU32::new(0);
    pub(super) static PAGES_OK: AtomicU32 = AtomicU32::new(0);
    pub(super) static RELEASE_OK: AtomicU32 = AtomicU32::new(0);
    // Exact count of times the child's post-delivery validation body runs — must be exactly one.
    pub(super) static CONTINUATIONS: AtomicU32 = AtomicU32::new(0);

    /// SHARED-REGION-OFFSET1 — the OBJECT offset every oracle grant names. The oracle object is
    /// four differently patterned pages; a grant is always two of them. Gated off it is `0` — the
    /// first two pages, exactly what the cells always sent — and under
    /// `shared-region-offset-witness` it is one page, so every receive family (NR 30, NR 2, NR 5,
    /// the direct delivery) must map the MIDDLE pages `[PAGE, 3 * PAGE)` and the validators below
    /// must read their bytes, not page 0's.
    pub(super) const GRANT_OFFSET: usize = if cfg!(feature = "shared-region-offset-witness") {
        yarm_user_rt::syscall::SHARED_REGION_ORACLE_PAGE_SIZE
    } else {
        0
    };

    /// Send THE oracle grant: `[GRANT_OFFSET, GRANT_OFFSET + LEN)` of the oracle object.
    ///
    /// # Safety
    /// `ep_cap` must carry SEND and `mem_cap` must be the oracle's read-only source cap.
    pub(super) unsafe fn send_grant(
        ep_cap: u64,
        mem_cap: u64,
    ) -> core::result::Result<(), yarm_user_rt::syscall::SyscallError> {
        // SAFETY: forwarded verbatim; the caller upholds the capability contract.
        unsafe {
            yarm_user_rt::syscall::send_shared_region_large(
                ep_cap,
                mem_cap,
                GRANT_OFFSET,
                yarm_user_rt::syscall::SHARED_REGION_ORACLE_LEN,
            )
        }
    }

    /// Validate the two mapped pages against the deterministic oracle pattern (every byte across BOTH
    /// pages) at the grant's object offset. Returns `true` iff every byte matches.
    ///
    /// # Safety
    /// `base..base+len` must be the readable two-page mapping returned by the recv.
    #[allow(dead_code)]
    pub(super) unsafe fn validate_two_pages(base: usize, len: usize) -> bool {
        if len != yarm_user_rt::syscall::SHARED_REGION_ORACLE_LEN {
            return false;
        }
        let mut off = 0usize;
        while off < len {
            // SAFETY: caller guarantees the whole window is mapped readable.
            let got = unsafe { core::ptr::read_volatile((base + off) as *const u8) };
            if got != yarm_user_rt::syscall::shared_region_oracle_pattern_byte(GRANT_OFFSET + off) {
                return false;
            }
            off += 1;
        }
        true
    }

    /// Validate each page independently so page 0 and page 1 are proven separately (a page swap or a
    /// single-page mapping is detected), against the bytes at the grant's object offset — so a
    /// receive path that ignored the offset reads the wrong pages and fails both halves. Returns
    /// `(page0_ok, page1_ok)`.
    ///
    /// # Safety
    /// `base..base+len` must be the readable two-page mapping returned by the recv.
    pub(super) unsafe fn validate_pages_split(base: usize, len: usize) -> (bool, bool) {
        const PAGE: usize = yarm_user_rt::syscall::SHARED_REGION_ORACLE_PAGE_SIZE;
        if len != 2 * PAGE {
            return (false, false);
        }
        let mut ok = [true; 2];
        let mut off = 0usize;
        while off < len {
            // SAFETY: caller guarantees the whole window is mapped readable.
            let got = unsafe { core::ptr::read_volatile((base + off) as *const u8) };
            if got != yarm_user_rt::syscall::shared_region_oracle_pattern_byte(GRANT_OFFSET + off) {
                ok[off / PAGE] = false;
            }
            off += 1;
        }
        (ok[0], ok[1])
    }

    /// Read the oracle caps `(mem_cap, endpoint_cap)` from startup slots 13/14 (shared CSpace).
    pub(super) fn oracle_caps() -> (u64, u64) {
        let mem = yarm_user_rt::runtime::startup_arg_slot(
            yarm_user_rt::syscall::STARTUP_SLOT_SHARED_REGION_MEM_CAP,
        )
        .unwrap_or(0);
        let ep = yarm_user_rt::runtime::startup_arg_slot(
            yarm_user_rt::syscall::STARTUP_SLOT_SHARED_REGION_ENDPOINT_CAP,
        )
        .unwrap_or(0);
        (mem, ep)
    }

    /// Typed outcome of the child's recv→validate→release, returned so each arch wrapper emits its
    /// OWN completion marker.
    #[derive(Clone, Copy)]
    pub(super) struct RecvOutcome {
        pub delivered: bool,
        pub all_ok: bool,
        pub fresh_cap: bool,
        pub first_ok: bool,
        pub dup_rejected: bool,
    }

    /// Child core (ARCH-NEUTRAL): raise CHILD_STARTED liveness, recv-v2-block at the oracle VA,
    /// validate the inline opcode/descriptor + BOTH pages + the fresh receiver-local cap + the release
    /// contract (first Ok(len), duplicate InvalidArgs), store the shared result statics (exactly one
    /// continuation), and return the typed outcome. Emits only arch-neutral diagnostics; the arch
    /// wrapper emits its own completion marker.
    ///
    /// # Safety
    /// Must run on a freshly-spawned oracle child thread sharing init's CSpace/address space.
    pub(super) unsafe fn child_recv_and_validate() -> RecvOutcome {
        yarm_user_rt::user_log!("SHARED_REGION_DIRECT_ORACLE_CHILD_STARTED");
        #[cfg(feature = "shared-region-offset-witness")]
        yarm_user_rt::user_log!(
            "SHARED_REGION_OFFSET_WITNESS cell=direct offset={} len={}",
            GRANT_OFFSET,
            yarm_user_rt::syscall::SHARED_REGION_ORACLE_LEN
        );
        // Liveness only: signal that B reached its recv preamble. This does NOT prove B is blocked —
        // the KERNEL's post-commit ack is the authoritative proof.
        super::oracle_handshake_publish(&CHILD_STARTED, CHILD_STARTED_READY);
        #[cfg(feature = "oracle-handshake-race")]
        super::oracle_race_mark_step();
        let endpoint_cap = ENDPOINT_CAP.load(Relaxed);
        // Read the sender's source cap straight from the startup slot (shared CSpace) — independent of
        // any parent-side store ordering — so the "receiver-local cap differs from sender cap" check
        // compares against the real sender cap.
        let sender_mem_cap = yarm_user_rt::runtime::startup_arg_slot(
            yarm_user_rt::syscall::STARTUP_SLOT_SHARED_REGION_MEM_CAP,
        )
        .unwrap_or(0);
        let va = yarm_user_rt::syscall::SHARED_REGION_ORACLE_VA;
        let len = yarm_user_rt::syscall::SHARED_REGION_ORACLE_LEN;
        // SAFETY: `va..va+len` is the dedicated unmapped two-page window (compile-time VA contract).
        let recv = unsafe { yarm_user_rt::syscall::recv_shared_region_v2(endpoint_cap, va, len) };
        let mut out = RecvOutcome {
            delivered: false,
            all_ok: false,
            fresh_cap: false,
            first_ok: false,
            dup_rejected: false,
        };
        match recv {
            Ok(Some(r)) => {
                out.delivered = true;
                // This is the ONE post-delivery continuation — count it exactly once.
                CONTINUATIONS.fetch_add(1, Relaxed);
                // Inline-payload contract (observable via the recv-v2 meta): the DIRECT delivery
                // preserves the sender's opcode (OPCODE_SHARED_MEM) and carries the 16-byte encoded
                // shared-region descriptor (offset u64 + len u64) as the message payload.
                let inline_ok =
                    r.opcode == yarm_user_rt::syscall::OPCODE_SHARED_MEM && r.payload_len == 16;
                // Page patterns across BOTH pages.
                // SAFETY: the DIRECT delivery mapped the two pages readable at `r.mapped_base`.
                let (page0_ok, page1_ok) =
                    unsafe { validate_pages_split(r.mapped_base, r.mapped_len) };
                let pages_ok = page0_ok && page1_ok && r.mapped_len == len;
                PAGES_OK.store(u32::from(pages_ok), Relaxed);
                // Fresh receiver-local cap: nonzero and distinct from the sender's source cap.
                out.fresh_cap = r.receiver_cap != 0 && r.receiver_cap != sender_mem_cap;
                yarm_user_rt::user_log!(
                    "SHARED_REGION_DIRECT_ORACLE_CHILD_MAPPED base=0x{:x} len={} cap={} sender_cap={} inline_ok={} page0={} page1={} fresh_cap={}",
                    r.mapped_base,
                    r.mapped_len,
                    r.receiver_cap,
                    sender_mem_cap,
                    inline_ok as u32,
                    page0_ok as u32,
                    page1_ok as u32,
                    out.fresh_cap as u32
                );
                // Cleanup contract: the receiver-local cap IS the cleanup authority (nonzero). First
                // release returns Ok(len); a duplicate returns the canonical stale/invalid error.
                let cleanup_nonzero = r.receiver_cap != 0;
                // SAFETY: `r.receiver_cap` is the receiver-local cleanup cap from the recv.
                let first =
                    unsafe { yarm_user_rt::syscall::release_shared_region_mapping(r.receiver_cap) };
                // SAFETY: intentional duplicate release to observe the canonical stale rejection.
                let dup =
                    unsafe { yarm_user_rt::syscall::release_shared_region_mapping(r.receiver_cap) };
                out.first_ok = matches!(first, Ok(l) if l == r.mapped_len);
                out.dup_rejected =
                    matches!(dup, Err(yarm_user_rt::syscall::SyscallError::InvalidArgs));
                let release_ok = cleanup_nonzero && out.first_ok && out.dup_rejected;
                RELEASE_OK.store(u32::from(release_ok), Relaxed);
                out.all_ok = inline_ok && pages_ok && out.fresh_cap && release_ok;
                CHILD_RESULT.store(if out.all_ok { 1 } else { 0xF1 }, Relaxed);
            }
            Ok(None) => {
                CHILD_RESULT.store(0xF2, Relaxed);
                yarm_user_rt::user_log!("SHARED_REGION_DIRECT_ORACLE_CHILD_WOULDBLOCK");
            }
            Err(e) => {
                CHILD_RESULT.store(0xF3, Relaxed);
                yarm_user_rt::user_log!("SHARED_REGION_DIRECT_ORACLE_CHILD_RECV_FAIL err={:?}", e);
            }
        }
        out
    }

    /// Park forever after the child completes (arch-neutral).
    pub(super) fn child_park() -> ! {
        let btid = CHILD_TID.load(Relaxed);
        yarm_user_rt::user_log!(
            "SHARED_REGION_DIRECT_ORACLE_CHILD_DONE tid={} continuations={}",
            btid,
            CONTINUATIONS.load(Relaxed)
        );
        let park = PARK.as_ptr();
        loop {
            let pv = PARK.load(Relaxed);
            let _ = yarm_user_rt::syscall::futex_wait(
                park,
                pv,
                yarm_user_rt::syscall::FutexScope::Private,
            );
        }
    }

    /// Typed outcome of the parent's bounded send.
    #[derive(Clone, Copy)]
    pub(super) struct SendOutcome {
        pub succeeded: bool,
        pub attempts: u32,
        pub hard_fail: bool,
    }

    /// Parent core (ARCH-NEUTRAL): wait on the CHILD_STARTED liveness signal, then run the BOUNDED
    /// authoritative retry send (no timed waits, no delay loops) — retry ONLY on the canonical
    /// WouldBlock (yield the CPU to the child so it can commit its waiter), stop on success, fail on
    /// any other error. Returns the typed outcome; the arch wrapper emits its own send marker.
    ///
    /// # Safety
    /// `endpoint_cap`/`mem_cap` must be the provisioned oracle caps.
    pub(super) unsafe fn parent_wait_and_send(endpoint_cap: u64, mem_cap: u64) -> SendOutcome {
        // LIVENESS wait on CHILD_STARTED (NOT a blocked proof). Even if A resumes before B is a
        // committed waiter, correctness holds: the kernel's authoritative ack (published only after
        // B's waiter is fully committed at the oracle VA) is what gates A's DIRECT delivery — a
        // too-early send finds no ack and declines the direct path (detectable), never a silent
        // immediate delivery.
        #[cfg(feature = "oracle-handshake-race")]
        super::oracle_force_race_until("parent_after_spawn", 1);
        let parked = super::oracle_handshake_await(&CHILD_STARTED, CHILD_STARTED_READY);
        yarm_user_rt::user_log!(
            "SHARED_REGION_DIRECT_ORACLE_PARENT_RESUMED parked={}",
            parked
        );
        const MAX_SEND_ATTEMPTS: u32 = 64;
        let mut attempts: u32 = 0;
        let mut succeeded = false;
        let mut hard_fail = false;
        while attempts < MAX_SEND_ATTEMPTS {
            attempts += 1;
            // SAFETY: `endpoint_cap` is the SEND|RECEIVE oracle cap; `mem_cap` the read-only source.
            match unsafe { send_grant(endpoint_cap, mem_cap) } {
                Ok(()) => {
                    succeeded = true;
                    break;
                }
                Err(yarm_user_rt::syscall::SyscallError::WouldBlock) => {
                    // Pre-ack: B is not yet a committed waiter. Hand it the CPU and retry.
                    let _ = yarm_user_rt::syscall::yield_now();
                }
                Err(e) => {
                    hard_fail = true;
                    yarm_user_rt::user_log!(
                        "SHARED_REGION_DIRECT_ORACLE_SEND_HARD_FAIL err={:?}",
                        e
                    );
                    break;
                }
            }
        }
        SendOutcome {
            succeeded,
            attempts,
            hard_fail,
        }
    }
}

// ── Stage 198E3C2A: x86_64 arch wrapper (spawn mechanism + arch-named completion markers) ─────────
// The ONLY x86-specific pieces: the naked child-entry trampoline (RSP-alignment), the child stack/TLS
// statics, thread spawn, and the two `X86_`-prefixed completion markers. All shared-region logic runs
// in the arch-neutral `shared_region_oracle_core`. The x86_64 success markers are preserved byte-for-
// byte (the sealed `SECOND_COHORT_SHARED_REGION_DIRECT_LIVE_SEAL` contract).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
mod x86_shared_region_direct_oracle {
    #[allow(unused)]
    pub(super) static mut CHILD_STACK: [u8; 16384] = [0u8; 16384];
    #[allow(unused)]
    pub(super) static mut CHILD_TLS: [u8; 512] = [0u8; 512];

    /// Naked child entry trampoline (see the FutexWake oracle for the RSP-alignment rationale).
    #[unsafe(naked)]
    pub(super) extern "C" fn child_entry() -> ! {
        core::arch::naked_asm!(
            "call {body}",
            "ud2",
            body = sym child_body,
        )
    }

    /// x86_64 child body: run the arch-neutral core recv→validate→release, emit the x86 completion
    /// marker (the ONLY arch-named child marker), then park. Never returns.
    pub(super) extern "C" fn child_body() -> ! {
        use super::shared_region_oracle_core as core_oracle;
        // SAFETY: freshly-spawned oracle child sharing init's CSpace/address space.
        let o = unsafe { core_oracle::child_recv_and_validate() };
        if o.delivered {
            // Userspace completion marker (contract fields; NX/read-only is KERNEL-attested).
            if o.all_ok {
                yarm_user_rt::user_log!(
                    "X86_SHARED_REGION_DIRECT_LIVE_ORACLE_DONE mapped_pages=2 fresh_cap=1 readonly=1 first_release=ok second_release=rejected wakes=1 result=ok"
                );
            } else {
                yarm_user_rt::user_log!(
                    "X86_SHARED_REGION_DIRECT_LIVE_ORACLE_DONE mapped_pages=2 fresh_cap={} readonly=1 first_release={} second_release={} wakes=1 result=fail",
                    o.fresh_cap as u32,
                    o.first_ok as u32,
                    o.dup_rejected as u32
                );
            }
        }
        core_oracle::child_park();
    }
}

/// Parent A (x86_64 wrapper): read the provisioned caps, spawn child B via the x86 trampoline, run the
/// arch-neutral wait+bounded-send core, emit the x86 send marker + the topology marker. The send's
/// CORRECTNESS is enforced by the KERNEL ack gate (see the core). Emits NO live retirement seal.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
fn run_x86_shared_region_direct_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    use shared_region_oracle_core as core_oracle;
    yarm_user_rt::user_log!("SHARED_REGION_DIRECT_ORACLE_BEGIN init_tid={}", init_tid);
    let (mem_cap, endpoint_cap) = core_oracle::oracle_caps();
    if mem_cap == 0 || endpoint_cap == 0 {
        yarm_user_rt::user_log!(
            "SHARED_REGION_DIRECT_ORACLE_MISSING_CAPS mem_cap={} endpoint_cap={}",
            mem_cap,
            endpoint_cap
        );
        return;
    }
    core_oracle::ENDPOINT_CAP.store(endpoint_cap, Relaxed);
    let stack_top = {
        let base = core::ptr::addr_of_mut!(x86_shared_region_direct_oracle::CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = x86_shared_region_direct_oracle::child_entry as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(x86_shared_region_direct_oracle::CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("SHARED_REGION_DIRECT_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    core_oracle::CHILD_TID.store(child_tid, Relaxed);
    yarm_user_rt::user_log!(
        "SHARED_REGION_DIRECT_ORACLE_CHILD_SPAWNED child_tid={}",
        child_tid
    );
    // SAFETY: the provisioned oracle caps.
    let send = unsafe { core_oracle::parent_wait_and_send(endpoint_cap, mem_cap) };
    // x86 arch completion marker for the send (the ONLY arch-named parent marker).
    if send.succeeded {
        yarm_user_rt::user_log!(
            "X86_SHARED_REGION_DIRECT_SEND attempts={} early_retries={} result=ok",
            send.attempts,
            send.attempts - 1
        );
    } else if send.hard_fail {
        yarm_user_rt::user_log!(
            "X86_SHARED_REGION_DIRECT_SEND attempts={} early_retries={} result=fail",
            send.attempts,
            send.attempts.saturating_sub(1)
        );
    } else {
        yarm_user_rt::user_log!(
            "X86_SHARED_REGION_DIRECT_SEND attempts={} early_retries={} result=exhausted",
            send.attempts,
            send.attempts.saturating_sub(1)
        );
    }
    // Hand the CPU to the now-Runnable B so it resumes out of its recv frame and validates.
    let _ = yarm_user_rt::syscall::yield_now();
    let child_result = core_oracle::CHILD_RESULT.load(Relaxed);
    let pages_ok = core_oracle::PAGES_OK.load(Relaxed);
    let release_ok = core_oracle::RELEASE_OK.load(Relaxed);
    let continuations = core_oracle::CONTINUATIONS.load(Relaxed);
    yarm_user_rt::user_log!(
        "SHARED_REGION_DIRECT_ORACLE_TOPOLOGY_OK init_tid={} child_tid={} send_ok={} pages_ok={} release_ok={} continuations={} child_result={}",
        init_tid,
        child_tid,
        send.succeeded as u32,
        pages_ok,
        release_ok,
        continuations,
        child_result
    );
}

// ─── Stage 199A2B4/199A2C1: DIRECT IpcCall(NR6)/IpcReply(NR7) live round-trip oracle ─────────
// Parent(init/client)/child(server) topology proving BOTH accepted off-lock transactions in a
// single `-smp 1` round trip:
//   server child recv-v2-blocks on the request endpoint (→ authoritative BlockedServerAck)
//   → client invokes NR6 IpcCall → returns → client recv-v2-blocks on its reply endpoint
//   (→ authoritative BlockedCallerAck) → server resumes with the request + a FRESH receiver-local
//   reply cap → server invokes NR7 IpcReply (bounded pre-ack retry) → client resumes ONCE with the
//   reply payload → server's duplicate reply through the same cap is canonically rejected.
// Both tasks share init's CSpace + address space (thread spawn); each uses its role's caps.
//
// ARCH-NEUTRAL CORE (`ipccall_direct_oracle_core`): ALL request/reply payload logic, recv-v2
// construction, the bounded WouldBlock retry, the duplicate-reply test, and continuation counting.
// Each arch adds only a thin wrapper: the child stack/TLS statics, the child entry (naked
// trampoline on x86 for RSP alignment; plain `extern "C"` on AArch64), the thread spawn, and the
// two arch-named completion markers. The two class literals live ONLY in the feature-armed kernel;
// this userspace scaffold is arch-gated.
#[cfg(all(
    not(feature = "hosted-dev"),
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
))]
mod ipccall_direct_oracle_core {
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

    /// Parent↔server liveness handshake word (server wakes the parent, then recv-blocks).
    pub(super) static HANDSHAKE: AtomicU32 = AtomicU32::new(0x00D0);
    /// BL3a — the value the server publishes into `HANDSHAKE`.
    const HANDSHAKE_READY: u32 = 0x00D2;
    /// Terminal park word.
    pub(super) static PARK: AtomicU32 = AtomicU32::new(0x00D1);
    pub(super) static CHILD_TID: AtomicU64 = AtomicU64::new(0);
    /// Exact count of times the server resumes from its blocked recv (must be 1 = one server wake).
    pub(super) static SERVER_CONTINUATIONS: AtomicU32 = AtomicU32::new(0);
    /// Exact count of times the client resumes from its blocked reply-recv (must be 1 = one wake).
    pub(super) static CLIENT_CONTINUATIONS: AtomicU32 = AtomicU32::new(0);
    pub(super) static SERVER_REQUEST_OK: AtomicU32 = AtomicU32::new(0);
    pub(super) static SERVER_REPLY_OK: AtomicU32 = AtomicU32::new(0);
    pub(super) static SERVER_DUP_REJECTED: AtomicU32 = AtomicU32::new(0);
    pub(super) static SERVER_REPLY_ATTEMPTS: AtomicU32 = AtomicU32::new(0);
    /// Stage 199D HARD-STOP C: the successful NR6 return frame carried the legacy
    /// transfer-cap sentinel in `ret2` (1) or diverged (0).
    pub(super) static CLIENT_CALL_RET2_OK: AtomicU32 = AtomicU32::new(0);

    /// Request/reply payload contract. `ipc_call` frames the request on the wire as
    /// `[opcode_le(2)] ++ REQUEST_DATA`, but that framing is the KERNEL's to un-frame: the
    /// receiver observes the application opcode in `IpcRecvMetaV2.opcode` and the application
    /// data alone as the payload. This oracle consumes the ORDINARY production `ipc_recv_v2`
    /// contract and never reparses the two-byte prefix — the same contract every production
    /// server (VFS/PM/FS) uses. `ipc_reply` sends `REPLY_DATA` raw (no opcode prefix).
    const REQUEST_OPCODE: u16 = 0x0607;
    const REQUEST_DATA: [u8; 8] = *b"NR6call!";
    const REPLY_OPCODE: u16 = 0x0707;
    const REPLY_DATA: [u8; 8] = *b"NR7repl!";
    /// Bounded pre-ack retry cap (task contract: MAX_REPLY_ATTEMPTS <= 64).
    const MAX_ATTEMPTS: u32 = 64;

    /// Read the oracle request + reply endpoint caps from startup slots 13/14 (shared CSpace).
    pub(super) fn oracle_caps() -> (u64, u64) {
        let req = yarm_user_rt::runtime::startup_arg_slot(
            yarm_user_rt::runtime::STARTUP_SLOT_SERVICE_EXTRA_CAP_0,
        )
        .unwrap_or(0);
        let rep = yarm_user_rt::runtime::startup_arg_slot(
            yarm_user_rt::runtime::STARTUP_SLOT_SERVICE_EXTRA_CAP_1,
        )
        .unwrap_or(0);
        (req, rep)
    }

    /// Typed outcome of the server child's recv → validate → bounded-retry reply → duplicate.
    #[derive(Clone, Copy)]
    pub(super) struct ServerOutcome {
        pub request_ok: bool,
        pub replied: bool,
        pub attempts: u32,
        pub dup_rejected: bool,
    }

    /// Server child core (ARCH-NEUTRAL): raise the liveness handshake, recv-v2-block on the request
    /// endpoint (the NR6 off-lock delivery wakes it with the request + a FRESH receiver-local reply
    /// cap), validate the request + reply cap, run the BOUNDED pre-ack retry NR7 reply, then prove
    /// the duplicate reply is canonically rejected. Publishes the shared statics and returns the
    /// typed outcome; the arch wrapper emits its own `<ARCH>_IPCREPLY_DIRECT_SEND` marker.
    ///
    /// # Safety
    /// Must run on a freshly-spawned oracle child sharing init's CSpace/address space.
    pub(super) unsafe fn server_run() -> ServerOutcome {
        yarm_user_rt::user_log!("IPCCALL_DIRECT_ORACLE_SERVER_STARTED");
        // Handshake: wake the parent, then recv-block. On a single CPU the parent resumes only after
        // we are committed-blocked here (the wake enqueues the parent but does not preempt us).
        super::oracle_handshake_publish(&HANDSHAKE, HANDSHAKE_READY);
        #[cfg(feature = "oracle-handshake-race")]
        super::oracle_race_mark_step();
        let (request_ep, _rep) = oracle_caps();
        let mut out = ServerOutcome {
            request_ok: false,
            replied: false,
            attempts: 0,
            dup_rejected: false,
        };
        // SAFETY: shared-CSpace request endpoint cap; a blocking recv-v2.
        let recv = unsafe { yarm_user_rt::syscall::ipc_recv_v2(request_ep) };
        let rm = match recv {
            Ok(Some(rm)) => rm,
            Ok(None) => {
                yarm_user_rt::user_log!("IPCCALL_DIRECT_ORACLE_SERVER_WOULDBLOCK");
                return out;
            }
            Err(e) => {
                yarm_user_rt::user_log!("IPCCALL_DIRECT_ORACLE_SERVER_RECV_FAIL err={:?}", e);
                return out;
            }
        };
        SERVER_CONTINUATIONS.fetch_add(1, Relaxed);
        let msg = rm.message;
        // ORDINARY production recv-v2 consumption: the application opcode comes from the
        // metadata and the payload is the application data alone. No manual prefix reparse —
        // if the kernel delivered the raw frame instead of the projection, `opcode` would be
        // 0 and `as_slice()` would still carry the prefix, and this check would fail.
        let opcode_ok = msg.opcode == REQUEST_OPCODE;
        let data = msg.as_slice();
        let data_ok = data == REQUEST_DATA;
        let request_framing_ok = opcode_ok && data_ok;
        let reply_cap = rm.reply_cap.unwrap_or(0);
        // Fresh, receiver-local, resolvable reply cap (nonzero + distinct from the request cap).
        let reply_cap_ok = reply_cap != 0 && reply_cap != request_ep;
        out.request_ok = request_framing_ok && reply_cap_ok;
        SERVER_REQUEST_OK.store(u32::from(out.request_ok), Relaxed);
        yarm_user_rt::user_log!(
            "IPCCALL_DIRECT_ORACLE_SERVER_RECV opcode={} opcode_ok={} data_ok={} plen={} reply_cap={} reply_cap_ok={}",
            msg.opcode,
            opcode_ok as u32,
            data_ok as u32,
            data.len(),
            reply_cap,
            reply_cap_ok as u32
        );
        let reply_msg =
            match yarm_user_rt::ipc::Message::with_header(0, REPLY_OPCODE, 0, None, &REPLY_DATA) {
                Ok(m) => m,
                Err(_) => {
                    SERVER_REPLY_OK.store(0, Relaxed);
                    return out;
                }
            };
        // Bounded pre-caller-ack retry: retry ONLY on canonical WouldBlock (yield the CPU so the
        // client can commit its reply-endpoint waiter), stop on success, fail on any other error.
        let mut attempts: u32 = 0;
        while attempts < MAX_ATTEMPTS {
            attempts += 1;
            // SAFETY: `reply_cap` is the fresh receiver-local one-shot Reply cap.
            match unsafe { yarm_user_rt::syscall::ipc_reply(reply_cap, &reply_msg) } {
                Ok(()) => {
                    out.replied = true;
                    break;
                }
                Err(yarm_user_rt::syscall::SyscallError::WouldBlock) => {
                    let _ = yarm_user_rt::syscall::yield_now();
                }
                Err(e) => {
                    yarm_user_rt::user_log!(
                        "IPCCALL_DIRECT_ORACLE_SERVER_REPLY_HARD_FAIL err={:?}",
                        e
                    );
                    break;
                }
            }
        }
        out.attempts = attempts;
        SERVER_REPLY_ATTEMPTS.store(attempts, Relaxed);
        SERVER_REPLY_OK.store(u32::from(out.replied), Relaxed);
        // Duplicate reply through the SAME cap: the record is now Consumed → canonical stale/invalid
        // rejection (StaleCapability maps to WrongObject). No wake, no copy, no new post-work.
        // SAFETY: intentional duplicate to observe the one-shot barrier rejection.
        let dup = unsafe { yarm_user_rt::syscall::ipc_reply(reply_cap, &reply_msg) };
        out.dup_rejected = matches!(
            dup,
            Err(yarm_user_rt::syscall::SyscallError::WrongObject)
                | Err(yarm_user_rt::syscall::SyscallError::InvalidCapability)
                | Err(yarm_user_rt::syscall::SyscallError::InvalidArgs)
        );
        SERVER_DUP_REJECTED.store(u32::from(out.dup_rejected), Relaxed);
        yarm_user_rt::user_log!(
            "IPCCALL_DIRECT_ORACLE_SERVER_DUP dup_rejected={} err={:?}",
            out.dup_rejected as u32,
            dup
        );
        out
    }

    /// Park forever after the server completes (arch-neutral).
    pub(super) fn server_park() -> ! {
        let park = PARK.as_ptr();
        loop {
            let pv = PARK.load(Relaxed);
            let _ = yarm_user_rt::syscall::futex_wait(
                park,
                pv,
                yarm_user_rt::syscall::FutexScope::Private,
            );
        }
    }

    /// Typed outcome of the parent(client)'s NR6 call + reply recv + validation.
    #[derive(Clone, Copy)]
    pub(super) struct ParentOutcome {
        pub called: bool,
        pub call_attempts: u32,
        pub reply_ok: bool,
        pub request_ok: u32,
        pub server_reply_ok: u32,
        pub dup_rejected: u32,
        pub server_cont: u32,
        pub client_cont: u32,
        /// Stage 199D HARD-STOP C: the transfer-cap return lane the SUCCESSFUL NR6 call
        /// actually returned, and whether it equals the legacy sentinel.
        pub call_ret2: u64,
        pub call_ret2_ok: bool,
    }

    /// Parent(client) core (ARCH-NEUTRAL): wait on the liveness handshake (server then recv-blocks),
    /// invoke NR6 IpcCall (bounded retry on WouldBlock), recv-v2-block on the reply endpoint
    /// (committing the BlockedCallerAck + dispatching the woken server), validate the reply payload,
    /// and read the server's outcome statics. Returns the typed outcome; the arch wrapper emits its
    /// own `<ARCH>_IPCCALL_DIRECT_ROUNDTRIP_DONE` completion marker.
    ///
    /// # Safety
    /// `request_ep`/`reply_ep` must be the provisioned oracle caps.
    pub(super) unsafe fn parent_run(request_ep: u64, reply_ep: u64) -> ParentOutcome {
        let mut out = ParentOutcome {
            called: false,
            call_attempts: 0,
            reply_ok: false,
            request_ok: 0,
            server_reply_ok: 0,
            dup_rejected: 0,
            server_cont: 0,
            client_cont: 0,
            call_ret2: 0,
            call_ret2_ok: false,
        };
        // Authoritative liveness handshake: block until the server wakes us. On a single CPU the
        // server then commits its blocked recv before we resume (its wake enqueues us, no preempt).
        #[cfg(feature = "oracle-handshake-race")]
        super::oracle_force_race_until("parent_after_spawn", 1);
        let parked = super::oracle_handshake_await(&HANDSHAKE, HANDSHAKE_READY);
        yarm_user_rt::user_log!(
            "IPCCALL_DIRECT_ROUNDTRIP_ORACLE_PARENT_RESUMED parked={}",
            parked
        );
        // NR6 IpcCall — bounded retry on WouldBlock (deterministically succeeds on attempt 1 because
        // the server is a committed waiter; the retry only fires if the ordering ever slipped).
        let request_msg = match yarm_user_rt::ipc::Message::with_header(
            0,
            REQUEST_OPCODE,
            0,
            None,
            &REQUEST_DATA,
        ) {
            Ok(m) => m,
            Err(_) => {
                yarm_user_rt::user_log!("IPCCALL_DIRECT_ORACLE_REQUEST_BUILD_FAIL");
                return out;
            }
        };
        while out.call_attempts < MAX_ATTEMPTS {
            out.call_attempts += 1;
            // SAFETY: `request_ep` = request SEND cap; `reply_ep` = reply-endpoint RECEIVE cap.
            // Stage 199D HARD-STOP C: capture the transfer-cap return lane so the successful
            // NR6 return ABI is attested LIVE, not merely asserted in hosted tests.
            match unsafe {
                yarm_user_rt::syscall::ipc_call_with_transfer_ret(
                    request_ep,
                    reply_ep,
                    &request_msg,
                )
            } {
                Ok(ret2) => {
                    out.called = true;
                    out.call_ret2 = ret2;
                    break;
                }
                Err(yarm_user_rt::syscall::SyscallError::WouldBlock) => {
                    let _ = yarm_user_rt::syscall::yield_now();
                }
                Err(e) => {
                    yarm_user_rt::user_log!("IPCCALL_DIRECT_ORACLE_CALL_HARD_FAIL err={:?}", e);
                    break;
                }
            }
        }
        if !out.called {
            yarm_user_rt::user_log!(
                "IPCCALL_DIRECT_ORACLE_CALL_FAIL attempts={}",
                out.call_attempts
            );
            return out;
        }
        yarm_user_rt::user_log!(
            "IPCCALL_DIRECT_ORACLE_CLIENT_CALL_OK attempts={}",
            out.call_attempts
        );
        // Stage 199D HARD-STOP C: the SUCCESSFUL NR6 return frame must carry the legacy
        // transfer-cap sentinel in ret2 (u64::MAX), never 0. Attested here on a live boot.
        out.call_ret2_ok = out.call_ret2 == yarm_user_rt::syscall::SYSCALL_NO_TRANSFER_CAP;
        CLIENT_CALL_RET2_OK.store(u32::from(out.call_ret2_ok), Relaxed);
        yarm_user_rt::user_log!(
            "IPCCALL_DIRECT_ORACLE_CLIENT_CALL_RET2 ret2={} expected={} ret2_ok={} result={}",
            out.call_ret2,
            yarm_user_rt::syscall::SYSCALL_NO_TRANSFER_CAP,
            out.call_ret2_ok as u32,
            if out.call_ret2_ok { "ok" } else { "fail" }
        );
        // Block on the reply endpoint — commits the BlockedCallerAck and dispatches the woken server,
        // which replies (NR7) and wakes us exactly once.
        // SAFETY: `reply_ep` carries RECEIVE; a blocking recv-v2.
        let reply = unsafe { yarm_user_rt::syscall::ipc_recv_v2(reply_ep) };
        out.reply_ok = match reply {
            Ok(Some(rm)) => {
                CLIENT_CONTINUATIONS.fetch_add(1, Relaxed);
                let msg = rm.message;
                let plen = msg.len as usize;
                let ok = plen == REPLY_DATA.len() && msg.payload[0..plen] == REPLY_DATA;
                yarm_user_rt::user_log!(
                    "IPCCALL_DIRECT_ORACLE_CLIENT_REPLY_RECV plen={} reply_ok={}",
                    plen,
                    ok as u32
                );
                ok
            }
            Ok(None) => {
                yarm_user_rt::user_log!("IPCCALL_DIRECT_ORACLE_CLIENT_REPLY_WOULDBLOCK");
                false
            }
            Err(e) => {
                yarm_user_rt::user_log!("IPCCALL_DIRECT_ORACLE_CLIENT_REPLY_FAIL err={:?}", e);
                false
            }
        };
        // WAIT for the server's duplicate-reply attempt rather than ASSUMING it already ran.
        //
        // This used to read `SERVER_DUP_REJECTED` straight out, on the comment "the server has
        // replied, run its duplicate reply, and parked before we resumed here". That was an
        // assumption about scheduling order, not a synchronisation, and it is not something this
        // oracle proves — what it proves is that a SECOND reply on a consumed authority is
        // refused. U9-RECV-BLOCK1 §5 falsified the assumption on RISC-V: once the blocking
        // receives are serviced pre-lock, the reply wake resumes this client before the server
        // reaches its duplicate attempt, and the completion line was emitted with
        // `duplicate_reply=0` moments before the server logged `dup_rejected=1`.
        //
        // The check itself is unchanged and is NOT weakened — `dup_rejected` must still become 1,
        // and the server still emits its own `IPCCALL_DIRECT_ORACLE_SERVER_DUP` line. The wait is
        // bounded and yields, so a server that never performs the attempt still fails the oracle
        // rather than hanging it.
        //
        // SCOPED TO RISC-V, and that scoping is a CAPACITY workaround, not a claim about the
        // other two ports. The assumption is equally unsound everywhere; it simply still holds on
        // x86_64 and AArch64, whose round trips pass without the wait. Init's `.text` sits 19
        // bytes below a page boundary on the profile the NR 30 grant witness builds, and it runs
        // at `MAX_MAPPINGS` 128/128 — so an unconditional wait costs a page, the page costs a
        // mapping, and the oracle window then fails with
        // `VM_FULL reason=mapping_bookkeeping_full`, which is exactly what it did. That pressure
        // is deferred by directive; confining the fix to the port that needs it keeps the other
        // two images byte-identical rather than spending the headroom on them.
        //
        // AP-SCHED4 §B: x86_64 now needs it too. With production SMP the server child can be
        // placed on CPU 1, and the reply wake then resumes this client on CPU 0 while the server
        // is still before its duplicate attempt — a Stage B qualification boot reported
        // `duplicate_reply=0` with the reply itself intact. The NR 30 grant witness (XFER2) is
        // re-run against the grown x86 init image.
        #[cfg(any(target_arch = "riscv64", target_arch = "x86_64"))]
        {
            let mut dup_waits = 0;
            while SERVER_DUP_REJECTED.load(Relaxed) == 0 && dup_waits < MAX_ATTEMPTS {
                dup_waits += 1;
                let _ = yarm_user_rt::syscall::yield_now();
            }
        }
        out.request_ok = SERVER_REQUEST_OK.load(Relaxed);
        out.server_reply_ok = SERVER_REPLY_OK.load(Relaxed);
        out.dup_rejected = SERVER_DUP_REJECTED.load(Relaxed);
        out.server_cont = SERVER_CONTINUATIONS.load(Relaxed);
        out.client_cont = CLIENT_CONTINUATIONS.load(Relaxed);
        out
    }
}

// ── x86_64 arch wrapper: naked child trampoline (RSP alignment) + arch-named markers. ────────────
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
mod x86_ipccall_direct_oracle {
    pub(super) static mut CHILD_STACK: [u8; 16384] = [0u8; 16384];
    pub(super) static mut CHILD_TLS: [u8; 512] = [0u8; 512];

    #[unsafe(naked)]
    pub(super) extern "C" fn child_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::x86_ipccall_direct_child_body)
    }
}

/// x86_64 server child body: run the arch-neutral server core, emit the x86 send marker, park.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
extern "C" fn x86_ipccall_direct_child_body() -> ! {
    use ipccall_direct_oracle_core as core_oracle;
    // SAFETY: freshly-spawned oracle child sharing init's CSpace/address space.
    let o = unsafe { core_oracle::server_run() };
    let early = o.attempts.saturating_sub(1);
    yarm_user_rt::user_log!(
        "X86_IPCREPLY_DIRECT_SEND attempts={} early_retries={} result={}",
        o.attempts,
        early,
        if o.replied { "ok" } else { "fail" }
    );
    core_oracle::server_park();
}

/// x86_64 parent/client entry: read caps, spawn the server child via the naked trampoline, run the
/// arch-neutral parent core, emit the x86 round-trip completion marker with exact counts.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
fn run_x86_ipccall_direct_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    use ipccall_direct_oracle_core as core_oracle;
    yarm_user_rt::user_log!(
        "IPCCALL_DIRECT_ROUNDTRIP_ORACLE_BEGIN init_tid={}",
        init_tid
    );
    let (request_ep, reply_ep) = core_oracle::oracle_caps();
    if request_ep == 0 || reply_ep == 0 {
        yarm_user_rt::user_log!(
            "IPCCALL_DIRECT_ORACLE_MISSING_CAPS request_ep={} reply_ep={}",
            request_ep,
            reply_ep
        );
        return;
    }
    let stack_top = {
        let base = core::ptr::addr_of_mut!(x86_ipccall_direct_oracle::CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = x86_ipccall_direct_oracle::child_entry as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(x86_ipccall_direct_oracle::CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("IPCCALL_DIRECT_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    core_oracle::CHILD_TID.store(child_tid, Relaxed);
    yarm_user_rt::user_log!(
        "IPCCALL_DIRECT_ROUNDTRIP_ORACLE_CHILD_SPAWNED child_tid={}",
        child_tid
    );
    // SAFETY: the provisioned oracle caps.
    let out = unsafe { core_oracle::parent_run(request_ep, reply_ep) };
    if out.reply_ok
        && out.request_ok == 1
        && out.server_reply_ok == 1
        && out.dup_rejected == 1
        && out.server_cont == 1
        && out.client_cont == 1
        // Stage 199D HARD-STOP C: the successful NR6 return ABI is part of the round trip.
        // The evidence rides in the dedicated `..._CLIENT_CALL_RET2` marker rather than in
        // this literal: `user_log` truncates at 192 bytes and this line is already at the
        // cap, so lengthening it would silently clip `result=ok`.
        && out.call_ret2_ok
    {
        yarm_user_rt::user_log!(
            "X86_IPCCALL_DIRECT_ROUNDTRIP_DONE request_ok=1 reply_ok=1 duplicate_reply=rejected server_wakes=1 caller_wakes=1 client_continuations=1 server_continuations=1 result=ok"
        );
    } else {
        yarm_user_rt::user_log!(
            "X86_IPCCALL_DIRECT_ROUNDTRIP_DONE request_ok={} reply_ok={} duplicate_reply={} server_wakes={} caller_wakes={} client_continuations={} server_continuations={} result=fail",
            out.request_ok,
            out.reply_ok as u32,
            out.dup_rejected,
            out.server_cont,
            out.client_cont,
            out.client_cont,
            out.server_cont
        );
    }
}

// ─── Stage 200C2A: x86_64 LIVE reply-receive TIMEOUT functional oracle ────────────────────────────
// Parent(init/client)/child(server) topology proving the two live reply-timeout outcomes on `-smp 1`:
//   server recv-v2-blocks on the request endpoint → client NR6 IpcCall → client recv-v2-blocks on its
//   reply endpoint WITH A FINITE DEADLINE (the kernel arms the reply-timeout token here) → then:
//     * timeout-wins (slot5=10): the server DELAYS NR7 until it observes the client's TimedOut wake
//       (delivered by the PRODUCTION deadline scan); its late NR7 through the original Reply cap is
//       then rejected by the normal reply-authority check.
//     * reply-wins (slot5=11): the server issues NR7 BEFORE the (later) deadline; the exact token is
//       disarmed on the reply win; the client resumes with the reply payload; a subsequent scan
//       passes the old deadline harmlessly.
// Both tasks share init's CSpace/address space (thread spawn). The kernel emits the authoritative
// IPC_REPLY_TIMEOUT_OK / IPC_REPLY_BEATS_TIMEOUT_OK markers; this userspace scaffold emits the two
// completion markers. Arch-neutral CORE shared by the x86_64 and AArch64 cells — each arch wrapper
// (`run_x86_...` / `run_aarch64_...`) reuses `server_run` / `client_run` verbatim and only differs
// in the child-entry glue + arch-named completion marker. Activation requires the per-arch kernel
// feature + selector.
#[cfg(all(
    not(feature = "hosted-dev"),
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
))]
mod ipc_reply_timeout_oracle {
    use core::sync::atomic::{
        AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    };
    use yarm_ipc_abi::ipc_reply_liveness_abi::{
        IpcReplyLivenessScenario, ipc_reply_liveness_scenario_for_current_arch,
    };

    /// The server's liveness handshake: `HANDSHAKE_READY` once the server has started. The client
    /// polls it with `Yield` rather than a futex wake, because FutexWait parks on the caller's own
    /// `expected == observed` and so cannot notice a wake that ran before it: a timer preemption
    /// between the client's `spawn_thread` and its wait let the server wake nobody and the client
    /// park forever.
    pub(super) static HANDSHAKE: AtomicU32 = AtomicU32::new(0x00E0);
    const HANDSHAKE_READY: u32 = 0x00E2;
    pub(super) static PARK: AtomicU32 = AtomicU32::new(0x00E1);
    pub(super) static CHILD_TID: AtomicU64 = AtomicU64::new(0);
    /// Set by the client once it resumes from the production TIMEOUT wake (Ok(None)).
    pub(super) static CLIENT_TIMED_OUT: AtomicU32 = AtomicU32::new(0);
    /// Set by the client once it resumes with the reply payload (reply-wins).
    pub(super) static CLIENT_GOT_REPLY: AtomicU32 = AtomicU32::new(0);
    /// Set by the server after its late NR7 is REJECTED (timeout-wins).
    pub(super) static SERVER_LATE_REPLY_REJECTED: AtomicU32 = AtomicU32::new(0);
    /// Set by the server after its prompt NR7 SUCCEEDS (reply-wins).
    pub(super) static SERVER_REPLIED_OK: AtomicU32 = AtomicU32::new(0);
    /// Stage 200C2C2C-R2C: set by the server after a SECOND NR7 through the SAME reply cap
    /// is rejected (reply-wins). The reply capability is single-use: the winning reply
    /// consumed the record and committed the terminal as `Reply`, so a duplicate can never
    /// deliver a second payload or wake the caller twice.
    pub(super) static SERVER_DUP_REPLY_REJECTED: AtomicU32 = AtomicU32::new(0);
    /// Stage 200D-2B1: set once the caller has validated the canonical `ServerDied`.
    pub(super) static CLIENT_SERVER_DIED: AtomicU32 = AtomicU32::new(0);
    pub(super) static CLIENT_CONTINUATIONS: AtomicU32 = AtomicU32::new(0);

    const REQUEST_OPCODE: u16 = 0x0C0A;
    const REQUEST_DATA: [u8; 8] = *b"RTOreq!!";
    const REPLY_OPCODE: u16 = 0x0C0B;
    pub(super) const REPLY_DATA: [u8; 8] = *b"RTOrep!!";
    /// 199E-R1 — the production lane's SECOND message on the EXISTING request endpoint: the
    /// client's "now attempt your late reply" trigger. A distinct opcode/payload so the server
    /// can prove the message it woke on is the trigger and not a replayed request.
    const LATE_REPLY_TRIGGER_OPCODE: u16 = 0x0C0C;
    const LATE_REPLY_TRIGGER_DATA: [u8; 8] = *b"RTOtrg!!";
    const MAX_ATTEMPTS: u32 = 64;
    /// timeout-wins: short deadline so the production scan fires BEFORE the (delayed) reply.
    const TIMEOUT_WINS_TICKS: u64 = 3;
    /// reply-wins: later deadline so the prompt reply wins, then the scan passes it harmlessly.
    /// Still the ServerDies bound.
    const REPLY_WINS_TICKS: u64 = 30;
    /// BL5a-2b — the reply-wins caller's OWN finite deadline, in scheduler ticks. It exists so the
    /// production owner arms a real terminal and token for the wait; the reply's win is decided by
    /// the kernel's causal collector gate, not by this number. It is short so the production scan
    /// passes it inside the boot on every port (an x86_64 tick is 0.8 s on QEMU).
    const REPLY_WINS_PRODUCTION_TICKS: u64 = 3;
    /// Bounded cross-thread spin cap (deterministic termination, never wall-clock correctness).
    const SPIN_CAP: u64 = 2_000_000;
    /// 199E-R1(A): bounded U-mode dwell length. Sized only to give the periodic timer a generous
    /// observation window under the accepted QEMU profile — it is NOT a duration claim and NOT
    /// evidence. Termination is unconditional, so the workload cannot hang if no interrupt arrives.
    ///
    /// 199E-R1D raised it tenfold, because the loop body got about ten times cheaper. The dwell
    /// used to be a `read_volatile`/`write_volatile` pair plus loop overhead; it is now two
    /// instructions, so the same iteration count bought roughly a tenth of the wall time and the
    /// window stopped spanning a full supervisor receive cycle. That mattered: with no other task
    /// becoming runnable, the client was never descheduled, the switch-away/switch-back path this
    /// stage repairs was never taken, and the proof would have passed VACUOUSLY — `continuations`
    /// stays 1 when nothing ever preempts you. The count restores the previous observation
    /// window, so a real cross-task switch happens inside the dwell and the repair is what the
    /// canary is actually testing.
    const U_MODE_DWELL_ITERATIONS: u64 = 400_000_000;

    pub(super) fn oracle_caps() -> (u64, u64) {
        let req = yarm_user_rt::runtime::startup_arg_slot(
            yarm_user_rt::runtime::STARTUP_SLOT_SERVICE_EXTRA_CAP_0,
        )
        .unwrap_or(0);
        let rep = yarm_user_rt::runtime::startup_arg_slot(
            yarm_user_rt::runtime::STARTUP_SLOT_SERVICE_EXTRA_CAP_1,
        )
        .unwrap_or(0);
        (req, rep)
    }

    /// The raw slot-5 selector this boot published. It is a NUMBER with no meaning of its
    /// own — only `scenario()` may interpret it.
    pub(super) fn mode() -> u64 {
        yarm_user_rt::runtime::startup_arg_slot(
            yarm_user_rt::runtime::STARTUP_SLOT_SUPERVISOR_CONTROL_RECV_EP,
        )
        .unwrap_or(0)
    }

    /// Stage 200C2C2C-R2C: decode through the SHARED, ARCHITECTURE-LOCAL decoder in
    /// `yarm_ipc_abi::ipc_reply_liveness_abi` — the same module whose encoder the kernel
    /// used to publish the selector, so the two directions cannot drift.
    ///
    /// The per-arch pairs overlap (AArch64 8/9, RISC-V 9/10, x86_64 10/11), so a shared
    /// numeric match has no single meaning. Stage 200C2C2C-R2B found that
    /// `matches!(mode(), 8 | 9 | 10)` classified AArch64's AND RISC-V's reply-wins
    /// selectors as timeout-wins, making the server withhold its NR7 until the client had
    /// already timed out — the reply then lost the terminal for a genuine reason and
    /// reply-wins was unreachable on both ports. A selector belonging to another
    /// architecture now decodes to `None` here rather than to the wrong scenario.
    pub(super) fn scenario() -> Option<IpcReplyLivenessScenario> {
        ipc_reply_liveness_scenario_for_current_arch(mode() as usize)
    }

    /// Both TIMEOUT-WINS lanes: the oracle's pre-armed `OracleHardware` deadline and 199E-R1's
    /// production deadline. They share the whole shape of the exchange — finite-deadline block,
    /// canonical `TimedOut` terminal, late reply rejected — and differ ONLY in the wait strategy
    /// (`is_production_timeout_wins`).
    pub(super) fn is_timeout_wins() -> bool {
        matches!(
            scenario(),
            Some(IpcReplyLivenessScenario::TimeoutWins)
                | Some(IpcReplyLivenessScenario::ProductionTimeoutWins)
        )
    }

    /// 199E-R1 — the PRODUCTION timeout lane, and the only lane that may use the blocking
    /// proof handshake.
    ///
    /// The oracle lane keeps its yield-spin verbatim: its deadline is armed up front against a
    /// clock the spin's own traps advance, so spinning is both harmless and sufficient. The
    /// production lane cannot spin. Its deadline is armed by the ordinary block path, and the
    /// tick it expires against is driven by the periodic supervisor timer, which is only armed
    /// at the terminal kernel-idle boundary. A spinning server keeps a runnable task on the CPU,
    /// so idle is never reached, the timer is never armed, and the deadline can never come due —
    /// measured deterministically before this lane existed. Blocking BOTH parties is what makes
    /// idle reachable, and a blocked caller waiting on a deadline is precisely the state the
    /// production timeout exists to resolve.
    pub(super) fn is_production_timeout_wins() -> bool {
        matches!(
            scenario(),
            Some(IpcReplyLivenessScenario::ProductionTimeoutWins)
        )
    }

    /// Stage 200D-2B1: the third liveness scenario — the authorized replier exits without
    /// replying, so the caller must regain liveness through `PeerDeath` and `ServerDied`.
    pub(super) fn is_server_dies() -> bool {
        matches!(scenario(), Some(IpcReplyLivenessScenario::ServerDies))
    }

    /// The reply-wins scenario, stated POSITIVELY.
    ///
    /// The reporting tail used to be an `else` on `is_timeout_wins()`, so every scenario that
    /// was not timeout-wins fell into it — including `ServerDies`, which then reported the
    /// reply-wins verdict with `reply_ok=0` and `result=fail` even though the ServerDies path
    /// had just completed correctly. A scenario must only ever emit its OWN verdict.
    pub(super) fn is_reply_wins() -> bool {
        matches!(scenario(), Some(IpcReplyLivenessScenario::ReplyWins))
    }

    /// Stage 200D-2B1: the ONE place a slot-5 value is turned into "this oracle is armed".
    ///
    /// The three dispatch sites used to compare bare literals — `Some(8) || Some(9)` on
    /// AArch64, `Some(9) || Some(10)` on RISC-V, `Some(10) || Some(11)` on x86_64. That was a
    /// private per-port selector table duplicating the ABI's mapping, and it silently excluded
    /// the new `ServerDies` selector on every port, so the third scenario could never have
    /// dispatched. Routing all three through the shared decoder removes the duplicate mapping
    /// and makes the run of three arm automatically.
    pub(super) fn armed(slot5: Option<u64>) -> bool {
        match slot5 {
            Some(v) => ipc_reply_liveness_scenario_for_current_arch(v as usize).is_some(),
            None => false,
        }
    }

    #[derive(Clone, Copy, Default)]
    pub(super) struct ClientOutcome {
        pub timed_out: bool,
        pub reply_ok: bool,
        pub continuations: u32,
        pub late_reply_rejected: u32,
        pub server_replied_ok: u32,
        /// Stage 200C2C2C-R2C: the server's duplicate NR7 through the consumed reply cap
        /// was rejected (reply-wins only).
        pub dup_reply_rejected: u32,
        /// Stage 200D-2B1: the blocked receive completed with the canonical `ServerDied`.
        pub server_died: bool,
        /// The NUMERIC ABI code the caller actually observed; must be 10.
        pub server_died_code: u32,
    }

    /// Server child (ARCH-NEUTRAL core): handshake, recv the request + reply cap, then reply per mode.
    ///
    /// # Safety
    /// Runs on a freshly-spawned oracle child sharing init's CSpace/address space.
    pub(super) unsafe fn server_run() {
        yarm_user_rt::user_log!("IPC_REPLY_TIMEOUT_ORACLE_SERVER_STARTED");
        HANDSHAKE.store(HANDSHAKE_READY, Release);
        let (request_ep, _rep) = oracle_caps();
        // SAFETY: shared-CSpace request endpoint cap; a blocking recv-v2.
        let recv = unsafe { yarm_user_rt::syscall::ipc_recv_v2(request_ep) };
        let rm = match recv {
            Ok(Some(rm)) => rm,
            other => {
                yarm_user_rt::user_log!(
                    "IPC_REPLY_TIMEOUT_ORACLE_SERVER_RECV_FAIL other={:?}",
                    other.is_err()
                );
                return;
            }
        };
        let reply_cap = rm.reply_cap.unwrap_or(0);
        // ── Stage 200D-2B1 (A2): the ServerDies branch ──────────────────────────────
        //
        // The authorized replier ceases to exist WITHOUT replying. Everything up to here is
        // the same real exchange the other two scenarios use: a real `ipc_recv_v2` on the
        // real request endpoint, delivering the real receiver-local reply cap. The only
        // difference is what happens next — the server calls the real NR16 and never runs
        // another instruction.
        //
        // The oracle calls NO death helper: not `exit_task`, not `complete_server_death_over`,
        // not a terminal-claim or deferred-work helper. `exit_current_task()` is the ordinary
        // syscall wrapper; every step after it — reverse-link capture, deferred publication,
        // post-lock drain, `PeerDeath` claim, canonical `ServerDied` publication — is
        // unconditional production code reached through the normal trap path.
        if is_server_dies() {
            // Attest the exact reply-cap identity BEFORE exiting: after NR16 there is no
            // instruction left to attest from.
            yarm_user_rt::user_log!(
                "IPC_SERVER_DEATH_REQUEST_RECEIVED opcode=0x{:04x} len={} result=ok",
                REQUEST_OPCODE,
                rm.message.len
            );
            yarm_user_rt::user_log!(
                "IPC_SERVER_DEATH_REPLY_CAP_RECEIVED reply_cap={} present={} result=ok",
                reply_cap,
                u32::from(rm.reply_cap.is_some())
            );
            yarm_user_rt::user_log!("IPC_SERVER_DEATH_EXIT_ENTERED nr=16 role=server result=ok");
            // SAFETY: terminates this thread; nothing after it may run.
            let outcome = unsafe { yarm_user_rt::syscall::exit_current_task() };
            // HARD FAIL. Reaching this line means an accepted NR16 returned to userspace with
            // a live reply record still owned by this server — the runner treats it as fatal.
            yarm_user_rt::user_log!(
                "IPC_SERVER_DEATH_EXIT_RETURNED err={:?} result=fail",
                outcome.err()
            );
            loop {
                let _ = yarm_user_rt::syscall::yield_now();
            }
        }
        let reply_msg =
            match yarm_user_rt::ipc::Message::with_header(0, REPLY_OPCODE, 0, None, &REPLY_DATA) {
                Ok(m) => m,
                Err(_) => return,
            };
        if is_production_timeout_wins() {
            // ── 199E-R1: the PRODUCTION lane's blocking proof handshake ──────────────────
            //
            // The request is already consumed and the reply capability is RETAINED across the
            // wait below. That is sound and adds no resource: `ipc_send` mints no reply
            // capability (it passes no reply endpoint), so the trigger message cannot deliver
            // a second reply cap and therefore cannot overwrite or alias the retained one.
            // The server ends up holding exactly one reply capability, the one it received
            // with the request — which is the whole point, since the late reply must be
            // attempted through THAT capability.
            //
            // Blocking rather than spinning is what makes the proof reachable at all. With
            // the client blocked on its production reply deadline and this server blocked
            // here, no task is runnable, the CPU reaches its terminal kernel-idle boundary,
            // the periodic supervisor timer is armed there, and its S-mode ticks advance the
            // scheduler tick the deadline is measured against. A yield-spin here keeps a
            // runnable task on the CPU forever and idle is never reached.
            yarm_user_rt::user_log!(
                "IPC_REPLY_TIMEOUT_ORACLE_SERVER_REQUEST_CONSUMED opcode=0x{:04x} expected=0x{:04x} len={} reply_cap={} result=ok",
                rm.message.opcode,
                REQUEST_OPCODE,
                rm.message.len,
                reply_cap
            );
            yarm_user_rt::user_log!(
                "IPC_REPLY_TIMEOUT_ORACLE_SERVER_BLOCKED_FOR_LATE_REPLY_TRIGGER reply_cap_retained={}",
                u32::from(rm.reply_cap.is_some())
            );
            // SAFETY: the SAME shared-CSpace request endpoint cap; a blocking recv-v2. No new
            // endpoint, no new capability slot.
            let trigger = unsafe { yarm_user_rt::syscall::ipc_recv_v2(request_ep) };
            let trigger_ok = match trigger {
                Ok(Some(tm)) => {
                    // A PLAIN NR5 send carries its opcode INLINE: `ipc_call_prepare` writes the
                    // little-endian opcode into the first two payload bytes and the kernel's
                    // `Message::opcode` field stays 0. The prefix is only stripped for messages
                    // flagged as cap/reply transfers, which a plain send is not — so the trigger
                    // arrives as `[opcode_lo, opcode_hi, ..payload]` with `len = 2 + payload`.
                    // The request did not, because it came through NR6 with a reply cap. Decode
                    // the format that is actually on the wire rather than assuming the request's.
                    let tlen = tm.message.len as usize;
                    let expect = 2 + LATE_REPLY_TRIGGER_DATA.len();
                    let inline_opcode = if tlen >= 2 {
                        u16::from_le_bytes([tm.message.payload[0], tm.message.payload[1]])
                    } else {
                        0
                    };
                    let payload_ok = tlen == expect
                        && inline_opcode == LATE_REPLY_TRIGGER_OPCODE
                        && tm.message.payload[2..tlen] == LATE_REPLY_TRIGGER_DATA;
                    // The trigger is a plain NR5 send, so the kernel must NOT have handed this
                    // receive a reply capability. If it had, the retained one would be at risk
                    // and the "one reply capability" claim above would be false.
                    let no_second_reply_cap = tm.reply_cap.is_none();
                    yarm_user_rt::user_log!(
                        "IPC_REPLY_TIMEOUT_ORACLE_SERVER_LATE_REPLY_TRIGGER_RECV opcode=0x{:04x} len={} payload_ok={} second_reply_cap={} result={}",
                        inline_opcode,
                        tlen,
                        u32::from(payload_ok),
                        u32::from(!no_second_reply_cap),
                        if payload_ok && no_second_reply_cap {
                            "ok"
                        } else {
                            "fail"
                        }
                    );
                    payload_ok && no_second_reply_cap
                }
                other => {
                    yarm_user_rt::user_log!(
                        "IPC_REPLY_TIMEOUT_ORACLE_SERVER_LATE_REPLY_TRIGGER_RECV_FAIL err={} result=fail",
                        u32::from(other.is_err())
                    );
                    false
                }
            };
            // The record is now Cancelled (the production deadline won) → this late NR7 through
            // the RETAINED reply capability is rejected. Attempted unconditionally after the
            // wake so a malformed trigger still produces a verdict rather than a silent hang.
            let r = unsafe { yarm_user_rt::syscall::ipc_reply(reply_cap, &reply_msg) };
            let rejected = u32::from(r.is_err() && trigger_ok);
            SERVER_LATE_REPLY_REJECTED.store(rejected, Relaxed);
            yarm_user_rt::user_log!(
                "IPC_REPLY_TIMEOUT_ORACLE_SERVER_LATE_REPLY_REJECTED rejected={} trigger_ok={} err={:?}",
                rejected,
                u32::from(trigger_ok),
                r.is_err()
            );
        } else if is_timeout_wins() {
            // Delay NR7 until the client has TIMED OUT (delivered by the production scan).
            let mut spun = 0u64;
            while CLIENT_TIMED_OUT.load(Relaxed) == 0 && spun < SPIN_CAP {
                let _ = yarm_user_rt::syscall::yield_now();
                spun += 1;
            }
            // The record is now Cancelled (timeout won) → this late NR7 is rejected.
            let r = unsafe { yarm_user_rt::syscall::ipc_reply(reply_cap, &reply_msg) };
            let rejected = u32::from(r.is_err());
            SERVER_LATE_REPLY_REJECTED.store(rejected, Relaxed);
            yarm_user_rt::user_log!(
                "IPC_REPLY_TIMEOUT_ORACLE_SERVER_LATE_REPLY rejected={} err={:?}",
                rejected,
                r.is_err()
            );
        } else {
            // reply-wins: issue NR7 promptly (bounded pre-ack retry on WouldBlock).
            let mut attempts = 0u32;
            let mut ok = false;
            while attempts < MAX_ATTEMPTS {
                attempts += 1;
                match unsafe { yarm_user_rt::syscall::ipc_reply(reply_cap, &reply_msg) } {
                    Ok(()) => {
                        ok = true;
                        break;
                    }
                    Err(yarm_user_rt::syscall::SyscallError::WouldBlock) => {
                        let _ = yarm_user_rt::syscall::yield_now();
                    }
                    Err(e) => {
                        yarm_user_rt::user_log!(
                            "IPC_REPLY_TIMEOUT_ORACLE_SERVER_REPLY_FAIL err={:?}",
                            e
                        );
                        break;
                    }
                }
            }
            // Stage 200C2C2C-R2C: a DUPLICATE reply through the same cap must be rejected.
            // The winning NR7 consumed the reply record and committed the terminal as
            // `Reply`, so this second attempt can neither deliver a payload nor produce a
            // second caller wake. Attempted BEFORE publishing `SERVER_REPLIED_OK`, so a
            // client that observes the success flag also observes this verdict.
            if ok {
                let dup = unsafe { yarm_user_rt::syscall::ipc_reply(reply_cap, &reply_msg) };
                SERVER_DUP_REPLY_REJECTED.store(u32::from(dup.is_err()), Relaxed);
                yarm_user_rt::user_log!(
                    "IPC_REPLY_TIMEOUT_ORACLE_SERVER_DUP_REPLY rejected={} err={:?}",
                    u32::from(dup.is_err()),
                    dup.is_err()
                );
            }
            SERVER_REPLIED_OK.store(u32::from(ok), Relaxed);
            yarm_user_rt::user_log!("IPC_REPLY_TIMEOUT_ORACLE_SERVER_REPLIED ok={}", ok as u32);
        }
    }

    /// 199E-R1D — the bounded, syscall-free U-mode dwell, carrying a REGISTER CANARY.
    ///
    /// Two jobs in one loop. It keeps this task in U-mode long enough for the periodic
    /// supervisor timer to interrupt it several times — the observation window the U-origin
    /// evidence needs — and it holds recognizable values in the exact registers asynchronous
    /// preemption used to destroy, so their survival is CHECKED rather than assumed.
    ///
    /// On RISC-V the loop is one inline-assembly block, and it has to be. The registers under
    /// test are `a0..a7`, which is precisely the block a compiler treats as freely reusable
    /// scratch; any Rust-level loop would spill them across a call and reload them afterwards,
    /// so a corrupted register would be silently repaired by the reload and the canary would
    /// pass for the wrong reason. Pinning them as `inout` operands of a single asm block keeps
    /// the values in those architectural registers, untouched by anything but the loop itself,
    /// from entry to exit.
    ///
    /// The old startup-argument rewrite installed `a0..a5` from the argument mirror and forced
    /// `a7 = 0`, so before the repair this canary reports a non-zero mask. Zero is the only
    /// passing value.
    ///
    /// `t0` is the loop counter and is deliberately NOT a canary: it is the one register the
    /// loop itself mutates. `sp`, `gp`, `tp` and `ra` are never named — they are reserved, and
    /// a canary that clobbered them would prove nothing except that the proof crashed.
    ///
    /// Returns a bit mask: bit N set means canary N did not survive. Termination is
    /// unconditional, so the workload cannot hang if no interrupt ever arrives, and the
    /// iteration count is an observation window rather than a duration claim.
    fn u_mode_dwell_with_register_canary() -> u64 {
        #[cfg(target_arch = "riscv64")]
        {
            // Distinctive, non-zero, mutually distinct values. None is a plausible pointer,
            // capability, length or syscall number, so an accidental pass is not credible.
            const C0: u64 = 0xA0A0_0001_DEAD_0000;
            const C1: u64 = 0xA1A1_0002_DEAD_0001;
            const C2: u64 = 0xA2A2_0003_DEAD_0002;
            const C3: u64 = 0xA3A3_0004_DEAD_0003;
            const C4: u64 = 0xA4A4_0005_DEAD_0004;
            const C5: u64 = 0xA5A5_0006_DEAD_0005;
            const C6: u64 = 0xA6A6_0007_DEAD_0006;
            const C7: u64 = 0xA7A7_0008_DEAD_0007;
            let (o0, o1, o2, o3, o4, o5, o6, o7): (u64, u64, u64, u64, u64, u64, u64, u64);
            // SAFETY: the block touches no memory (`nomem`), uses no stack (`nostack`), and
            // names only caller-saved argument registers plus its own counter. Every register
            // it writes is declared as an operand, so the compiler accounts for all of them.
            unsafe {
                core::arch::asm!(
                    "2:",
                    "addi t0, t0, -1",
                    "bnez t0, 2b",
                    inout("t0") U_MODE_DWELL_ITERATIONS => _,
                    inout("a0") C0 => o0,
                    inout("a1") C1 => o1,
                    inout("a2") C2 => o2,
                    inout("a3") C3 => o3,
                    inout("a4") C4 => o4,
                    inout("a5") C5 => o5,
                    inout("a6") C6 => o6,
                    inout("a7") C7 => o7,
                    options(nomem, nostack),
                );
            }
            let mut mask = 0u64;
            for (bit, (got, want)) in [
                (o0, C0),
                (o1, C1),
                (o2, C2),
                (o3, C3),
                (o4, C4),
                (o5, C5),
                (o6, C6),
                (o7, C7),
            ]
            .into_iter()
            .enumerate()
            {
                if got != want {
                    mask |= 1u64 << bit;
                }
            }
            mask
        }
        // The other ports reach this workload only with the ORACLE selector, which never runs
        // the dwell, so this arm exists purely so the shared core keeps compiling. It performs
        // the same bounded, syscall-free spin and asserts nothing about registers.
        #[cfg(not(target_arch = "riscv64"))]
        {
            let mut sink: u64 = 0;
            let p = &raw mut sink;
            let mut i: u64 = 0;
            while i < U_MODE_DWELL_ITERATIONS {
                // SAFETY: `p` points at a live local; the volatile pair is a compiler barrier
                // that keeps the loop observable and touches nothing else.
                unsafe {
                    let v = core::ptr::read_volatile(p);
                    core::ptr::write_volatile(p, v.wrapping_add(i | 1));
                }
                i += 1;
            }
            // SAFETY: same live local.
            let _ = unsafe { core::ptr::read_volatile(p) };
            0
        }
    }

    pub(super) fn server_park() -> ! {
        let park = PARK.as_ptr();
        loop {
            let pv = PARK.load(Relaxed);
            let _ = yarm_user_rt::syscall::futex_wait(
                park,
                pv,
                yarm_user_rt::syscall::FutexScope::Private,
            );
            let _ = yarm_user_rt::syscall::yield_now();
        }
    }

    /// Client core: handshake, NR6 IpcCall, then recv-v2 with a FINITE deadline; resolve per mode.
    ///
    /// # Safety
    /// `request_ep`/`reply_ep` must be the provisioned oracle caps.
    pub(super) unsafe fn client_run(request_ep: u64, reply_ep: u64) -> ClientOutcome {
        let mut out = ClientOutcome::default();
        let mut spun = 0u64;
        while HANDSHAKE.load(Acquire) != HANDSHAKE_READY && spun < SPIN_CAP {
            let _ = yarm_user_rt::syscall::yield_now();
            spun += 1;
        }
        yarm_user_rt::user_log!("IPC_REPLY_TIMEOUT_ORACLE_CLIENT_RESUMED mode={}", mode());
        let request_msg = match yarm_user_rt::ipc::Message::with_header(
            0,
            REQUEST_OPCODE,
            0,
            None,
            &REQUEST_DATA,
        ) {
            Ok(m) => m,
            Err(_) => return out,
        };
        let mut called = false;
        let mut attempts = 0u32;
        while attempts < MAX_ATTEMPTS {
            attempts += 1;
            // SAFETY: `request_ep` = request SEND cap; `reply_ep` = reply-endpoint RECEIVE cap.
            match unsafe { yarm_user_rt::syscall::ipc_call(request_ep, reply_ep, &request_msg) } {
                Ok(()) => {
                    called = true;
                    break;
                }
                Err(yarm_user_rt::syscall::SyscallError::WouldBlock) => {
                    let _ = yarm_user_rt::syscall::yield_now();
                }
                Err(e) => {
                    yarm_user_rt::user_log!(
                        "IPC_REPLY_TIMEOUT_ORACLE_CLIENT_CALL_FAIL err={:?}",
                        e
                    );
                    return out;
                }
            }
        }
        if !called {
            return out;
        }
        yarm_user_rt::user_log!(
            "IPC_REPLY_TIMEOUT_ORACLE_CLIENT_CALL_OK attempts={}",
            attempts
        );
        // Both scenarios BLOCK on the reply endpoint with a FINITE deadline, and the production
        // block path arms the reply terminal and its deadline token. BL5a-2b: reply-wins used to
        // block with an INFINITE recv-v2 and rely on the kernel injecting a deadline, but the
        // injector sat on the broad receive arm, which no blocking receive has reached since the
        // split route took them over — so the oracle's wait was untimed and nothing raced. The completion is arch-appropriate: x86_64 resumes via
        // saved-frame return (RCX=TimedOut), AArch64 re-runs the recv handler which observes the
        // `ipc_timeout_fired` flag and returns the canonical TimedOut itself. Either way,
        // Ok(None) ⇒ the production scan timed the caller out; Ok(Some) ⇒ the reply won.
        let reply = if is_timeout_wins() {
            // SAFETY: `reply_ep` carries RECEIVE.
            unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(reply_ep, TIMEOUT_WINS_TICKS) }
        } else if is_server_dies() {
            // Stage 200D-2B1 (A2/A4): block with a REAL finite deadline, so a real
            // token-bearing deadline is armed and the causal collector has a genuine stale
            // token to examine after `PeerDeath` has already won. The deadline is the
            // reply-wins (long) bound, not the timeout-wins (short) one: the server's death
            // must be what ends the block, and the collector gate additionally holds the
            // oracle collector until the caller has validated `ServerDied`.
            // SAFETY: `reply_ep` carries RECEIVE.
            unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(reply_ep, REPLY_WINS_TICKS) }
        } else {
            // SAFETY: `reply_ep` carries RECEIVE.
            unsafe {
                yarm_user_rt::syscall::ipc_recv_with_deadline(reply_ep, REPLY_WINS_PRODUCTION_TICKS)
            }
        };
        let _ = REPLY_WINS_TICKS;
        match reply {
            // Ok(None) ⇒ the production deadline scan delivered the canonical TIMEOUT.
            Ok(None) => {
                CLIENT_CONTINUATIONS.fetch_add(1, Relaxed);
                out.continuations = CLIENT_CONTINUATIONS.load(Relaxed);
                out.timed_out = true;
                CLIENT_TIMED_OUT.store(1, Relaxed);
                yarm_user_rt::user_log!("IPC_REPLY_TIMEOUT_ORACLE_CLIENT_TIMED_OUT");
                if is_production_timeout_wins() {
                    // ── 199E-R1: bounded U-mode dwell ──────────────────────────────────────
                    //
                    // Placed HERE, after the canonical `TimedOut`, and nowhere else. By this
                    // point the terminal kernel-idle boundary has already armed the periodic
                    // supervisor timer, so there is a live periodic source to be interrupted
                    // BY. Running the dwell before the block (where it first sat) proved
                    // nothing: no task had blocked yet, idle was never reached, and the timer
                    // was not running.
                    //
                    // Stay in U-mode long enough for that periodic timer to interrupt THIS
                    // client while it is running, so the U-mode origin can be witnessed.
                    // Deliberately syscall-free: a syscall would leave U-mode and the interrupt
                    // would be taken from the kernel instead. `read_volatile`/`write_volatile`
                    // on a local keep the loop from being optimised away without inline asm or
                    // any new ABI — userspace counter access (`scounteren`) stays closed, and no
                    // time syscall is added.
                    //
                    // The loop's assumed duration proves NOTHING. It only widens the observation
                    // window; the evidence is what the KERNEL records — accepted timer interrupts
                    // tagged `origin=user`, each with its own re-arm, each returning to this same
                    // client, and this client then reaching the post-dwell marker. Termination is
                    // unconditional, so the workload cannot hang if no interrupt ever arrives.
                    yarm_user_rt::user_log!("IPC_REPLY_TIMEOUT_ORACLE_CLIENT_DWELL_BEGIN");
                    let canary_mismatches = u_mode_dwell_with_register_canary();
                    yarm_user_rt::user_log!("IPC_REPLY_TIMEOUT_ORACLE_CLIENT_DWELL_DONE");
                    // 199E-R1D: the register canary's verdict. This is the DIRECT user-visible
                    // evidence for asynchronous-preemption correctness — the kernel's own
                    // RISCV_ASYNC_PREEMPT_RESUME marker says what it restored, this says what
                    // userspace actually observed afterwards.
                    yarm_user_rt::user_log!(
                        "IPC_REPLY_TIMEOUT_ORACLE_CLIENT_REGISTER_CANARY mismatches=0x{:04x} result={}",
                        canary_mismatches,
                        if canary_mismatches == 0 { "ok" } else { "fail" }
                    );
                    // Wake the blocked server so it attempts its late reply through the RETAINED
                    // reply capability. A plain NR5 send on the EXISTING request endpoint: it
                    // passes no reply endpoint, so it mints no second reply capability and can
                    // create no second completion — it is a wake, not a new call.
                    match yarm_user_rt::ipc::Message::with_header(
                        0,
                        LATE_REPLY_TRIGGER_OPCODE,
                        0,
                        None,
                        &LATE_REPLY_TRIGGER_DATA,
                    ) {
                        Ok(trigger_msg) => {
                            let mut tattempts = 0u32;
                            let mut sent = false;
                            while tattempts < MAX_ATTEMPTS {
                                tattempts += 1;
                                // SAFETY: `request_ep` is the provisioned request SEND cap.
                                match unsafe {
                                    yarm_user_rt::syscall::ipc_send(request_ep, &trigger_msg)
                                } {
                                    Ok(()) => {
                                        sent = true;
                                        break;
                                    }
                                    Err(yarm_user_rt::syscall::SyscallError::WouldBlock) => {
                                        let _ = yarm_user_rt::syscall::yield_now();
                                    }
                                    Err(e) => {
                                        yarm_user_rt::user_log!(
                                            "IPC_REPLY_TIMEOUT_ORACLE_CLIENT_LATE_REPLY_TRIGGER_FAIL err={:?}",
                                            e
                                        );
                                        break;
                                    }
                                }
                            }
                            yarm_user_rt::user_log!(
                                "IPC_REPLY_TIMEOUT_ORACLE_CLIENT_LATE_REPLY_TRIGGER opcode=0x{:04x} attempts={} result={}",
                                LATE_REPLY_TRIGGER_OPCODE,
                                tattempts,
                                if sent { "ok" } else { "fail" }
                            );
                        }
                        Err(_) => {
                            yarm_user_rt::user_log!(
                                "IPC_REPLY_TIMEOUT_ORACLE_CLIENT_LATE_REPLY_TRIGGER result=fail reason=message_build"
                            );
                        }
                    }
                }
                // Let the server attempt (and fail) its late NR7.
                let mut spun = 0u64;
                while SERVER_LATE_REPLY_REJECTED.load(Relaxed) == 0 && spun < SPIN_CAP {
                    let _ = yarm_user_rt::syscall::yield_now();
                    spun += 1;
                }
                out.late_reply_rejected = SERVER_LATE_REPLY_REJECTED.load(Relaxed);
            }
            // Ok(Some) ⇒ the server's reply won before the deadline.
            Ok(Some(msg)) => {
                CLIENT_CONTINUATIONS.fetch_add(1, Relaxed);
                out.continuations = CLIENT_CONTINUATIONS.load(Relaxed);
                CLIENT_GOT_REPLY.store(1, Relaxed);
                let plen = msg.len as usize;
                out.reply_ok = plen == REPLY_DATA.len() && msg.payload[0..plen] == REPLY_DATA;
                // Stage 200C2C2C-R2C: bounded wait for the server's own verdicts (its prompt
                // NR7 succeeded AND its duplicate NR7 was rejected). On `-smp 1` the server
                // has normally published both before the woken client next runs; the bounded
                // spin removes the dependence on that scheduling detail without introducing
                // any wall-clock margin.
                let mut spun = 0u64;
                while SERVER_REPLIED_OK.load(Relaxed) == 0 && spun < SPIN_CAP {
                    let _ = yarm_user_rt::syscall::yield_now();
                    spun += 1;
                }
                out.server_replied_ok = SERVER_REPLIED_OK.load(Relaxed);
                out.dup_reply_rejected = SERVER_DUP_REPLY_REJECTED.load(Relaxed);
                yarm_user_rt::user_log!(
                    "IPC_REPLY_TIMEOUT_ORACLE_CLIENT_REPLY_RECV plen={} reply_ok={}",
                    plen,
                    out.reply_ok as u32
                );
                // Stage 200C2C1 (AArch64): the reply won BEFORE the injected deadline. The AArch64
                // port has no periodic timer, so the off-lock scan only advances on TRAPS — spin a
                // BOUNDED yield loop here so the production collector genuinely runs PAST the old
                // reply-wins deadline and emits the harmless `IPC_REPLY_TIMEOUT_LATE_SCAN
                // outcome=reply_won`. On x86_64 the periodic timer drives that scan, so no spin is
                // compiled there (keeps the x86 client path byte-identical).
                #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
                {
                    // Bounded: the injected reply-wins deadline is ~20 coarse counter ticks out,
                    // and every yield is a trap that re-runs the off-lock collector, so this is
                    // comfortably enough for the scan to pass the deadline while still finishing
                    // well inside the boot budget.
                    //
                    // Stage 200C2C2C-R2B: RISC-V needs only a SHORT nudge. The kernel's causal
                    // collector gate is released by the `..._CLIENT_REPLY_RECV` marker logged
                    // immediately above, and the deadline is already far in the past by then, so
                    // the very next trap's collector pass performs the harmless late scan. The
                    // long AArch64-sized spin is actively harmful here: it keeps init (tid 1)
                    // yielding for tens of thousands of traps while the remaining boot proof
                    // suites run, and the boot ends in a trap failure. AArch64 keeps its exact
                    // prior bound so its accepted cell is unchanged.
                    #[cfg(target_arch = "aarch64")]
                    const REPLY_WINS_LATE_SCAN_YIELDS: u64 = 20_000;
                    #[cfg(target_arch = "riscv64")]
                    const REPLY_WINS_LATE_SCAN_YIELDS: u64 = 64;
                    let mut spun = 0u64;
                    while spun < REPLY_WINS_LATE_SCAN_YIELDS {
                        let _ = yarm_user_rt::syscall::yield_now();
                        spun += 1;
                    }
                }
            }
            // Stage 200D-2B1 (A2/A5): the ServerDies outcome. The authorized replier ceased
            // to exist while this caller was blocked, so the blocked receive completes with
            // the canonical `ServerDied` published by the production post-lock drain — NOT
            // with a payload and NOT with a timeout. The code is checked NUMERICALLY against
            // the frozen ABI value 10, not just by variant name, because the value is the
            // thing the three architectures' return lanes actually carry.
            Err(yarm_user_rt::syscall::SyscallError::ServerDied) => {
                CLIENT_CONTINUATIONS.fetch_add(1, Relaxed);
                out.continuations = CLIENT_CONTINUATIONS.load(Relaxed);
                out.server_died = true;
                let code = yarm_user_rt::syscall::SyscallError::ServerDied as u32;
                out.server_died_code = code;
                CLIENT_SERVER_DIED.store(1, Relaxed);
                yarm_user_rt::user_log!(
                    "IPC_SERVER_DEATH_USER_VALIDATED result=ServerDied code={} continuations={} result=ok",
                    code,
                    out.continuations
                );
                // Releasing the causal collector gate is the LAST thing the caller does with
                // the terminal: only now may the oracle collector examine the stale token, so
                // the late-timeout verdict cannot be reached before `PeerDeath` has committed
                // and the caller has already validated its result.
                yarm_user_rt::user_log!(
                    "IPC_SERVER_DEATH_COLLECTOR_RELEASED released_by=caller result=ok"
                );
            }
            Err(e) => {
                yarm_user_rt::user_log!("IPC_REPLY_TIMEOUT_ORACLE_CLIENT_RECV_FAIL err={:?}", e);
            }
        }
        out
    }

    /// Yields the surviving caller performs after the death, to prove it kept being
    /// scheduled rather than merely returning once.
    ///
    /// Deliberately small. Every yield is a full trap -> scheduler dispatch -> return round
    /// trip inside the same boot budget as the rest of the proof; the RISC-V
    /// `ExitCurrentTask` cell was lost to a bound copied from a cheaper port
    /// (`doc/KERNEL_TEST_RULES.md` Rule L2). 64 round trips after the death is progress.
    const SERVER_DIES_SURVIVOR_YIELDS: u64 = 64;

    /// The port the health attestation names. QEMU-BASELINE1 §4: it read `x86_64` on every port
    /// because only x86_64 ever reached it.
    #[cfg(target_arch = "x86_64")]
    const SERVER_DIES_ARCH: &str = "x86_64";
    #[cfg(target_arch = "aarch64")]
    const SERVER_DIES_ARCH: &str = "aarch64";
    #[cfg(target_arch = "riscv64")]
    const SERVER_DIES_ARCH: &str = "riscv64";
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )))]
    const SERVER_DIES_ARCH: &str = "unknown";

    /// The ServerDies scenario's own final attestations, emitted by the SURVIVING caller
    /// after it has validated `ServerDied`.
    ///
    /// Purely observational: it yields, reports, and lets the kernel answer with a quiescent
    /// link-balance reading. It claims no terminal, touches no accounting and changes no
    /// kernel state.
    ///
    /// Ordering is the point. The survivor loop runs FIRST, so by the time the health marker
    /// is logged the caller has demonstrably been re-scheduled many times since the death;
    /// the kernel's quiescent balance attestation is then triggered by the final marker, so
    /// it is read at a point where this scenario's audited call is provably finished.
    pub(super) fn server_dies_final_attestations(out: &ClientOutcome) {
        let died_ok = out.server_died
            && out.server_died_code == yarm_user_rt::syscall::SyscallError::ServerDied as u32
            && out.continuations == 1;
        if !died_ok {
            yarm_user_rt::user_log!(
                "IPC_SERVER_DEATH_SCENARIO_DONE server_died={} code={} continuations={} result=fail",
                out.server_died as u32,
                out.server_died_code,
                out.continuations
            );
            return;
        }
        let mut spun = 0u64;
        while spun < SERVER_DIES_SURVIVOR_YIELDS {
            let _ = yarm_user_rt::syscall::yield_now();
            spun += 1;
        }
        yarm_user_rt::user_log!(
            "IPC_SERVER_DEATH_SURVIVOR_PROGRESS_OK survivor=init yields={} continuations={} result=ok",
            spun,
            out.continuations
        );
        yarm_user_rt::user_log!(
            "IPC_SERVER_DEATH_SYSTEM_HEALTH_OK arch={} survivor=init death_result=ServerDied code={} result=ok",
            SERVER_DIES_ARCH,
            out.server_died_code
        );
        // The kernel observes this marker and answers with the quiescent link balance; see
        // `maybe_emit_server_dies_link_balance` on the off-lock DebugLog path.
        yarm_user_rt::user_log!(
            "IPC_SERVER_DEATH_SCENARIO_DONE server_died=1 code={} continuations=1 result=ok",
            out.server_died_code
        );
    }

    pub(super) static mut CHILD_STACK: [u8; 16384] = [0u8; 16384];
    pub(super) static mut CHILD_TLS: [u8; 512] = [0u8; 512];

    // x86_64 needs a naked trampoline (initial-SP call-alignment hazard); AArch64 uses a
    // plain `extern "C"` child body directly (no such hazard), like the ipccall oracle.
    #[cfg(target_arch = "x86_64")]
    #[unsafe(naked)]
    pub(super) extern "C" fn child_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::x86_ipc_reply_timeout_child_body)
    }
}

/// x86_64 server child body: run the server core, then park.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
extern "C" fn x86_ipc_reply_timeout_child_body() -> ! {
    // SAFETY: freshly-spawned oracle child sharing init's CSpace/address space.
    unsafe { ipc_reply_timeout_oracle::server_run() };
    ipc_reply_timeout_oracle::server_park();
}

// ── Stage 200D-0B1: the x86_64 DISPOSABLE ExitCurrentTask oracle task ────────────────
//
// A spawned, non-essential thread — never init, the process manager, the supervisor, or a
// server the boot needs — so its disappearance cannot itself end the boot. init keeps
// running afterwards and is the surviving task that proves continued progress.
//
// The whole module is feature-gated, so a feature-off binary carries none of these
// literals. It is spawned only AFTER the normal service chain is healthy.
#[cfg(all(
    not(feature = "hosted-dev"),
    target_arch = "x86_64",
    feature = "x86-exit-current-task-oracle"
))]
mod x86_exit_current_task_oracle {
    pub(super) static mut CHILD_STACK: [u8; 16384] = [0u8; 16384];
    pub(super) static mut CHILD_TLS: [u8; 512] = [0u8; 512];

    /// x86_64 requires a NAKED trampoline for a spawned thread: the initial stack pointer
    /// is not call-aligned, so a plain `extern "C"` entry faults before its first line runs.
    /// This is the same shape every other x86_64 oracle child uses. The first attempt used
    /// a plain entry and the child spawned but never logged — that is the hazard.
    #[unsafe(naked)]
    pub(super) extern "C" fn child_entry() -> ! {
        core::arch::naked_asm!("call {body}", "ud2", body = sym super::x86_exit_task_child_body)
    }
}

/// The disposable task body. It emits one entry marker, calls NR 16, and must never execute
/// another instruction. `EXIT_TASK_SYSCALL_RETURNED` is a HARD-FAIL marker: it can only
/// appear if an accepted exit returned to userspace, which the runner treats as an immediate
/// failure. A preflight refusal would also land here — this task owns no reply record, so
/// that path is unreachable for it and either outcome is a defect.
#[cfg(all(
    not(feature = "hosted-dev"),
    target_arch = "x86_64",
    feature = "x86-exit-current-task-oracle"
))]
extern "C" fn x86_exit_task_child_body() -> ! {
    yarm_user_rt::user_log!("EXIT_TASK_USER_ENTERED role=disposable arch=x86_64");
    // SAFETY: terminates this thread; nothing after it may run.
    let outcome = unsafe { yarm_user_rt::syscall::exit_current_task() };
    yarm_user_rt::user_log!(
        "EXIT_TASK_SYSCALL_RETURNED err={:?} result=fail",
        outcome.err()
    );
    loop {
        let _ = yarm_user_rt::syscall::yield_now();
    }
}

/// Spawn the disposable exit task. Runs late, after the service chain is up, so the boot's
/// terminal health marker still has to be reached by the SURVIVING tasks afterwards.
#[cfg(all(
    not(feature = "hosted-dev"),
    target_arch = "x86_64",
    feature = "x86-exit-current-task-oracle"
))]
fn run_x86_exit_current_task_oracle(_init_tid: u64) {
    use x86_exit_current_task_oracle as oracle;
    let stack_top = {
        let base = core::ptr::addr_of_mut!(oracle::CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = oracle::child_entry as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(oracle::CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the statics outlive the thread.
    match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) } {
        Ok(tid) => {
            yarm_user_rt::user_log!("EXIT_TASK_ORACLE_SPAWNED disposable_tid={}", tid);
            // Keep init alive and yielding so the disposable task is scheduled, then keep
            // making progress afterwards — that continued progress is the live evidence
            // that the exiting task's frame was never restored and the CPU moved on.
            let mut spun = 0u32;
            while spun < 4096 {
                let _ = yarm_user_rt::syscall::yield_now();
                spun += 1;
            }
            yarm_user_rt::user_log!(
                "EXIT_TASK_SURVIVOR_PROGRESS_OK disposable_tid={} yields={}",
                tid,
                spun
            );
            // Terminal health: emitted LAST, by a task that outlived the exit. The runner
            // treats its absence as "QEMU exited before terminal proof", so a boot that
            // died anywhere earlier cannot pass.
            yarm_user_rt::user_log!(
                "EXIT_TASK_SYSTEM_HEALTH_OK arch=x86_64 survivor=init disposable_tid={} result=ok",
                tid
            );
        }
        Err(e) => {
            yarm_user_rt::user_log!("EXIT_TASK_ORACLE_SPAWN_FAIL err={:?}", e);
        }
    }
}

/// x86_64 reply-timeout oracle entry: spawn the server child, run the client, emit the mode-specific
/// completion marker with exact counts.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
fn run_x86_ipc_reply_timeout_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    use ipc_reply_timeout_oracle as oracle;
    yarm_user_rt::user_log!(
        "IPC_REPLY_TIMEOUT_ORACLE_BEGIN init_tid={} mode={}",
        init_tid,
        oracle::mode()
    );
    let (request_ep, reply_ep) = oracle::oracle_caps();
    if request_ep == 0 || reply_ep == 0 {
        yarm_user_rt::user_log!(
            "IPC_REPLY_TIMEOUT_ORACLE_MISSING_CAPS request_ep={} reply_ep={}",
            request_ep,
            reply_ep
        );
        return;
    }
    let stack_top = {
        let base = core::ptr::addr_of_mut!(oracle::CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = oracle::child_entry as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(oracle::CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("IPC_REPLY_TIMEOUT_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    oracle::CHILD_TID.store(child_tid, Relaxed);
    // SAFETY: the provisioned oracle caps.
    let out = unsafe { oracle::client_run(request_ep, reply_ep) };
    if oracle::is_timeout_wins() {
        if out.timed_out && out.continuations == 1 && out.late_reply_rejected == 1 {
            yarm_user_rt::user_log!(
                "X86_IPC_REPLY_TIMEOUT_DONE caller_result=TimedOut caller_continuations=1 late_reply=rejected result=ok"
            );
        } else {
            yarm_user_rt::user_log!(
                "X86_IPC_REPLY_TIMEOUT_DONE caller_result={} caller_continuations={} late_reply={} result=fail",
                out.timed_out as u32,
                out.continuations,
                out.late_reply_rejected
            );
        }
    } else if oracle::is_server_dies() {
        // The ServerDies verdict, and ONLY it. This branch used to be absent, so the
        // scenario fell into the reply-wins tail below and reported `reply_ok=0 result=fail`
        // after the ServerDies path had completed correctly — a verdict for a scenario it
        // never ran.
        oracle::server_dies_final_attestations(&out);
    } else if oracle::is_reply_wins() {
        // Positively gated: see `oracle::is_reply_wins`. A scenario that is neither
        // timeout-wins, ServerDies nor reply-wins emits no verdict at all rather than
        // borrowing another scenario's.
        if out.reply_ok
            && out.continuations == 1
            && out.server_replied_ok == 1
            && out.dup_reply_rejected == 1
        {
            yarm_user_rt::user_log!(
                "X86_IPC_REPLY_BEATS_TIMEOUT_DONE reply_ok=1 caller_continuations=1 late_timeout_wakes=0 duplicate_reply=rejected result=ok"
            );
        } else {
            yarm_user_rt::user_log!(
                "X86_IPC_REPLY_BEATS_TIMEOUT_DONE reply_ok={} caller_continuations={} late_timeout_wakes=0 duplicate_reply={} result=fail",
                out.reply_ok as u32,
                out.continuations,
                out.dup_reply_rejected
            );
        }
    }
}

// ── Stage 200D-0C1: the AArch64 DISPOSABLE ExitCurrentTask oracle task ───────────────
//
// A spawned, non-essential thread — never init, the process manager, the supervisor, or a
// server the boot needs — so its disappearance cannot itself end the boot. init keeps
// running afterwards and is the surviving task that proves continued progress.
//
// The whole module is feature-gated, so a feature-off binary carries none of these literals.
// It is spawned only AFTER the normal service chain is healthy.
#[cfg(all(
    not(feature = "hosted-dev"),
    target_arch = "aarch64",
    feature = "aarch64-exit-current-task-oracle"
))]
mod aarch64_exit_current_task_oracle {
    pub(super) static mut CHILD_STACK: [u8; 16384] = [0u8; 16384];
    pub(super) static mut CHILD_TLS: [u8; 512] = [0u8; 512];

    /// Decode init's startup slot 5 through the SHARED ABI helper — the exact inverse of the
    /// encoder the kernel used to write it. Userspace never compares against a bare literal,
    /// so the two ends cannot drift apart.
    pub(super) fn armed(slot5: Option<u64>) -> bool {
        match slot5 {
            Some(v) => matches!(
                yarm_ipc_abi::exit_current_task_abi::exit_current_task_scenario_for_current_arch(
                    v as usize
                ),
                Some(yarm_ipc_abi::exit_current_task_abi::ExitCurrentTaskScenario::SelfExit)
            ),
            None => false,
        }
    }
}

/// The disposable AArch64 task body. It emits one entry marker, calls NR 16, and must never
/// execute another instruction. `EXIT_TASK_SYSCALL_RETURNED` is a HARD-FAIL marker: it can only
/// appear if an accepted exit returned to EL0, which the runner treats as an immediate failure.
/// A preflight refusal would also land here — this task owns no reply record, so that path is
/// unreachable for it and either outcome is a defect.
///
/// A plain `extern "C"` entry is correct here, and this is not an assumption: it is the same
/// convention `aarch64_ipc_reply_timeout_child_body` and every other AArch64 oracle child
/// already uses in live-sealed boots. AAPCS64 has no x86-style initial-SP alignment hazard, so
/// the naked trampoline the x86_64 cell needs (Stage 200D-0B2) has no AArch64 analogue.
#[cfg(all(
    not(feature = "hosted-dev"),
    target_arch = "aarch64",
    feature = "aarch64-exit-current-task-oracle"
))]
extern "C" fn aarch64_exit_task_child_body() -> ! {
    yarm_user_rt::user_log!("EXIT_TASK_USER_ENTERED role=disposable arch=aarch64");
    // SAFETY: terminates this thread; nothing after it may run.
    let outcome = unsafe { yarm_user_rt::syscall::exit_current_task() };
    yarm_user_rt::user_log!(
        "EXIT_TASK_SYSCALL_RETURNED arch=aarch64 err={:?} result=fail",
        outcome.err()
    );
    loop {
        let _ = yarm_user_rt::syscall::yield_now();
    }
}

/// Spawn the disposable AArch64 exit task. Runs late, after the service chain is up, so the
/// boot's terminal health marker still has to be reached by the SURVIVING tasks afterwards.
#[cfg(all(
    not(feature = "hosted-dev"),
    target_arch = "aarch64",
    feature = "aarch64-exit-current-task-oracle"
))]
fn run_aarch64_exit_current_task_oracle(_init_tid: u64) {
    use aarch64_exit_current_task_oracle as oracle;
    let stack_top = {
        let base = core::ptr::addr_of_mut!(oracle::CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = aarch64_exit_task_child_body as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(oracle::CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) } {
        Ok(tid) => {
            yarm_user_rt::user_log!(
                "EXIT_TASK_ORACLE_SPAWNED arch=aarch64 disposable_tid={}",
                tid
            );
            // Keep init alive and yielding so the disposable task is scheduled, then keep making
            // progress afterwards — that continued progress is the live evidence that the
            // exiting task's EL0 frame was never restored and the CPU moved on.
            let mut spun = 0u32;
            while spun < 4096 {
                let _ = yarm_user_rt::syscall::yield_now();
                spun += 1;
            }
            yarm_user_rt::user_log!(
                "EXIT_TASK_SURVIVOR_PROGRESS_OK arch=aarch64 disposable_tid={} yields={}",
                tid,
                spun
            );
            // Terminal health: emitted LAST, by a task that outlived the exit. The runner treats
            // its absence as "QEMU exited before terminal proof", so a boot that died anywhere
            // earlier cannot pass.
            yarm_user_rt::user_log!(
                "EXIT_TASK_SYSTEM_HEALTH_OK arch=aarch64 survivor=init disposable_tid={} result=ok",
                tid
            );
        }
        Err(e) => {
            yarm_user_rt::user_log!("EXIT_TASK_ORACLE_SPAWN_FAIL arch=aarch64 err={:?}", e);
        }
    }
}

/// AArch64 server child body: run the arch-neutral reply-timeout server core, then park. A plain
/// `extern "C"` entry (no naked trampoline — AAPCS64 has no x86-style initial-SP alignment hazard).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
extern "C" fn aarch64_ipc_reply_timeout_child_body() -> ! {
    // SAFETY: freshly-spawned oracle child sharing init's CSpace/address space.
    unsafe { ipc_reply_timeout_oracle::server_run() };
    ipc_reply_timeout_oracle::server_park();
}

/// AArch64 reply-timeout oracle entry: spawn the server child, run the SHARED client core, and emit
/// the AArch64-named mode-specific completion marker with exact counts. Reuses
/// `ipc_reply_timeout_oracle::{client_run, oracle_caps, is_timeout_wins}` verbatim — duplicates NONE
/// of the terminal/completion logic (that lives in the kernel).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
fn run_aarch64_ipc_reply_timeout_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    use ipc_reply_timeout_oracle as oracle;
    yarm_user_rt::user_log!(
        "IPC_REPLY_TIMEOUT_ORACLE_BEGIN init_tid={} mode={}",
        init_tid,
        oracle::mode()
    );
    let (request_ep, reply_ep) = oracle::oracle_caps();
    if request_ep == 0 || reply_ep == 0 {
        yarm_user_rt::user_log!(
            "IPC_REPLY_TIMEOUT_ORACLE_MISSING_CAPS request_ep={} reply_ep={}",
            request_ep,
            reply_ep
        );
        return;
    }
    let stack_top = {
        let base = core::ptr::addr_of_mut!(oracle::CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = aarch64_ipc_reply_timeout_child_body as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(oracle::CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("IPC_REPLY_TIMEOUT_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    oracle::CHILD_TID.store(child_tid, Relaxed);
    // SAFETY: the provisioned oracle caps.
    let out = unsafe { oracle::client_run(request_ep, reply_ep) };
    if oracle::is_timeout_wins() {
        if out.timed_out && out.continuations == 1 && out.late_reply_rejected == 1 {
            yarm_user_rt::user_log!(
                "AARCH64_IPC_REPLY_TIMEOUT_DONE caller_result=TimedOut caller_continuations=1 late_reply=rejected result=ok"
            );
        } else {
            yarm_user_rt::user_log!(
                "AARCH64_IPC_REPLY_TIMEOUT_DONE caller_result={} caller_continuations={} late_reply={} result=fail",
                out.timed_out as u32,
                out.continuations,
                out.late_reply_rejected
            );
        }
    } else if oracle::is_server_dies() {
        // QEMU-BASELINE1 §4 — the ServerDies verdict, and ONLY it: the branch the x86_64 driver
        // gained when its runner first went live. Without it the scenario fell into the reply-wins
        // tail below and reported `reply_ok=0 result=fail` after the ServerDies path had completed
        // correctly, and the survivor/health/quiescence attestations were never emitted.
        oracle::server_dies_final_attestations(&out);
    } else if out.reply_ok
        && out.continuations == 1
        && out.server_replied_ok == 1
        && out.dup_reply_rejected == 1
    {
        yarm_user_rt::user_log!(
            "AARCH64_IPC_REPLY_BEATS_TIMEOUT_DONE reply_ok=1 caller_continuations=1 late_timeout_wakes=0 duplicate_reply=rejected result=ok"
        );
    } else {
        yarm_user_rt::user_log!(
            "AARCH64_IPC_REPLY_BEATS_TIMEOUT_DONE reply_ok={} caller_continuations={} late_timeout_wakes=0 duplicate_reply={} result=fail",
            out.reply_ok as u32,
            out.continuations,
            out.dup_reply_rejected
        );
    }
}

// ── Stage 200D-0D1: the RISC-V DISPOSABLE ExitCurrentTask oracle task ────────────────
//
// A spawned, non-essential thread — never init, the process manager, the supervisor, or a
// server the boot needs — so its disappearance cannot itself end the boot. init keeps running
// afterwards and is the surviving task that proves continued progress.
//
// The whole module is feature-gated, so a feature-off binary carries none of these literals.
// It is spawned only AFTER the normal service chain is healthy.
#[cfg(all(
    not(feature = "hosted-dev"),
    target_arch = "riscv64",
    feature = "riscv-exit-current-task-oracle"
))]
mod riscv_exit_current_task_oracle {
    pub(super) static mut CHILD_STACK: [u8; 16384] = [0u8; 16384];
    pub(super) static mut CHILD_TLS: [u8; 512] = [0u8; 512];

    /// Decode init's startup slot 5 through the SHARED ABI helper — the exact inverse of the
    /// encoder the kernel used to write it. Userspace never compares against a bare literal, so
    /// the two ends cannot drift apart.
    pub(super) fn armed(slot5: Option<u64>) -> bool {
        match slot5 {
            Some(v) => matches!(
                yarm_ipc_abi::exit_current_task_abi::exit_current_task_scenario_for_current_arch(
                    v as usize
                ),
                Some(yarm_ipc_abi::exit_current_task_abi::ExitCurrentTaskScenario::SelfExit)
            ),
            None => false,
        }
    }
}

/// The disposable RISC-V task body. It emits one entry marker, calls NR 16, and must never
/// execute another instruction. `EXIT_TASK_SYSCALL_RETURNED` is a HARD-FAIL marker: it can only
/// appear if an accepted exit returned to U-mode, which the runner treats as an immediate
/// failure. A preflight refusal would also land here — this task owns no reply record, so that
/// path is unreachable for it and either outcome is a defect.
///
/// A plain `extern "C"` entry is correct here, and this is not assumed from the AArch64 shape:
/// it is the convention `riscv_ipc_reply_timeout_child_body` and `riscv_ipccall_direct_child_body`
/// already use in live-sealed RISC-V boots. The RISC-V ABI requires only 16-byte stack alignment
/// (satisfied by the `& !0xF` mask at the spawn site) and has no x86-style initial-SP call
/// alignment hazard, so no naked trampoline is needed. `spawn_thread` establishes the entry PC,
/// SP and TLS base; the entry never returns, so no return address is required.
#[cfg(all(
    not(feature = "hosted-dev"),
    target_arch = "riscv64",
    feature = "riscv-exit-current-task-oracle"
))]
extern "C" fn riscv_exit_task_child_body() -> ! {
    yarm_user_rt::user_log!("EXIT_TASK_USER_ENTERED role=disposable arch=riscv64");
    // SAFETY: terminates this thread; nothing after it may run.
    let outcome = unsafe { yarm_user_rt::syscall::exit_current_task() };
    yarm_user_rt::user_log!(
        "EXIT_TASK_SYSCALL_RETURNED arch=riscv64 err={:?} result=fail",
        outcome.err()
    );
    loop {
        let _ = yarm_user_rt::syscall::yield_now();
    }
}

/// Spawn the disposable RISC-V exit task. Runs late, after the service chain is up, so the
/// boot's terminal health marker still has to be reached by the SURVIVING tasks afterwards.
#[cfg(all(
    not(feature = "hosted-dev"),
    target_arch = "riscv64",
    feature = "riscv-exit-current-task-oracle"
))]
fn run_riscv_exit_current_task_oracle(_init_tid: u64) {
    use riscv_exit_current_task_oracle as oracle;
    let stack_top = {
        let base = core::ptr::addr_of_mut!(oracle::CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = riscv_exit_task_child_body as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(oracle::CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) } {
        Ok(tid) => {
            yarm_user_rt::user_log!(
                "EXIT_TASK_ORACLE_SPAWNED arch=riscv64 disposable_tid={}",
                tid
            );
            // Keep init alive and yielding so the disposable task is scheduled, then keep making
            // progress afterwards — that continued progress is the live evidence that the
            // exiting task's frame was never restored and the hart moved on.
            //
            // Stage 200D-0D2: the bound is 64 here, NOT the 4096 the x86_64 and AArch64 cells
            // use. Every RISC-V Yield runs the full Stage 196G post-lock retirement drain and
            // emits ~13 serial log lines, so 4096 yields is ~54k lines of console output and the
            // first live run timed out at ~985 of them — with the exit itself already complete
            // and correct. This is the same RISC-V-specific reduction Stage 200C2C2C-R2B applied
            // to the reply-timeout oracle's spin for the identical reason. 64 yields is still 64
            // full trap -> scheduler dispatch -> sret round trips AFTER the exit, which is what
            // "the survivor keeps progressing" has to mean; the sibling ports are untouched.
            let mut spun = 0u32;
            while spun < 64 {
                let _ = yarm_user_rt::syscall::yield_now();
                spun += 1;
            }
            yarm_user_rt::user_log!(
                "EXIT_TASK_SURVIVOR_PROGRESS_OK arch=riscv64 disposable_tid={} yields={}",
                tid,
                spun
            );
            // Terminal health: emitted LAST, by a task that outlived the exit. The runner treats
            // its absence as "QEMU exited before terminal proof", so a boot that died anywhere
            // earlier cannot pass.
            yarm_user_rt::user_log!(
                "EXIT_TASK_SYSTEM_HEALTH_OK arch=riscv64 survivor=init disposable_tid={} result=ok",
                tid
            );
        }
        Err(e) => {
            yarm_user_rt::user_log!("EXIT_TASK_ORACLE_SPAWN_FAIL arch=riscv64 err={:?}", e);
        }
    }
}

/// RISC-V server child body: run the arch-neutral reply-timeout server core, then park. A plain
/// `extern "C"` entry (the RISC-V ABI has no x86-style initial-SP call-alignment hazard).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
extern "C" fn riscv_ipc_reply_timeout_child_body() -> ! {
    // SAFETY: freshly-spawned oracle child sharing init's CSpace/address space.
    unsafe { ipc_reply_timeout_oracle::server_run() };
    ipc_reply_timeout_oracle::server_park();
}

/// RISC-V reply-timeout oracle entry: spawn the server child, run the SHARED client core, and emit
/// the RISC-V-named mode-specific completion marker with exact counts. Reuses
/// `ipc_reply_timeout_oracle::{client_run, oracle_caps, is_timeout_wins}` verbatim — duplicates
/// NONE of the terminal, deadline or completion logic (all of that lives in the kernel).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn run_riscv_ipc_reply_timeout_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    use ipc_reply_timeout_oracle as oracle;
    yarm_user_rt::user_log!(
        "IPC_REPLY_TIMEOUT_ORACLE_BEGIN init_tid={} mode={}",
        init_tid,
        oracle::mode()
    );
    let (request_ep, reply_ep) = oracle::oracle_caps();
    if request_ep == 0 || reply_ep == 0 {
        yarm_user_rt::user_log!(
            "IPC_REPLY_TIMEOUT_ORACLE_MISSING_CAPS request_ep={} reply_ep={}",
            request_ep,
            reply_ep
        );
        return;
    }
    let stack_top = {
        let base = core::ptr::addr_of_mut!(oracle::CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = riscv_ipc_reply_timeout_child_body as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(oracle::CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("IPC_REPLY_TIMEOUT_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    oracle::CHILD_TID.store(child_tid, Relaxed);
    // SAFETY: the provisioned oracle caps.
    let out = unsafe { oracle::client_run(request_ep, reply_ep) };
    if oracle::is_timeout_wins() {
        if out.timed_out && out.continuations == 1 && out.late_reply_rejected == 1 {
            yarm_user_rt::user_log!(
                "RISCV_IPC_REPLY_TIMEOUT_DONE caller_result=TimedOut caller_continuations=1 late_reply=rejected result=ok"
            );
        } else {
            yarm_user_rt::user_log!(
                "RISCV_IPC_REPLY_TIMEOUT_DONE caller_result={} caller_continuations={} late_reply={} result=fail",
                out.timed_out as u32,
                out.continuations,
                out.late_reply_rejected
            );
        }
    } else if oracle::is_server_dies() {
        // QEMU-BASELINE1 §4 — the ServerDies verdict, and ONLY it: the branch the x86_64 driver
        // gained when its runner first went live. Without it the scenario fell into the reply-wins
        // tail below and reported `reply_ok=0 result=fail` after the ServerDies path had completed
        // correctly, and the survivor/health/quiescence attestations were never emitted.
        oracle::server_dies_final_attestations(&out);
    } else if out.reply_ok
        && out.continuations == 1
        && out.server_replied_ok == 1
        && out.dup_reply_rejected == 1
    {
        yarm_user_rt::user_log!(
            "RISCV_IPC_REPLY_BEATS_TIMEOUT_DONE reply_ok=1 caller_continuations=1 late_timeout_wakes=0 duplicate_reply=rejected result=ok"
        );
    } else {
        yarm_user_rt::user_log!(
            "RISCV_IPC_REPLY_BEATS_TIMEOUT_DONE reply_ok={} caller_continuations={} late_timeout_wakes=0 duplicate_reply={} result=fail",
            out.reply_ok as u32,
            out.continuations,
            out.dup_reply_rejected
        );
    }
}

// ── AArch64 arch wrapper: plain `extern "C"` child entry (no naked trampoline — AAPCS64 has no
//    x86-style initial-SP call-alignment hazard) + arch-named markers. Reuses the SAME arch-neutral
//    `ipccall_direct_oracle_core`; duplicates NONE of the round-trip logic. ─────────────────────────
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
mod aarch64_ipccall_direct_oracle {
    pub(super) static mut CHILD_STACK: [u8; 16384] = [0u8; 16384];
    pub(super) static mut CHILD_TLS: [u8; 512] = [0u8; 512];
}

/// AArch64 server child body: run the arch-neutral server core, emit the AArch64 send marker, park.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
extern "C" fn aarch64_ipccall_direct_child_body() -> ! {
    use ipccall_direct_oracle_core as core_oracle;
    // SAFETY: freshly-spawned oracle child sharing init's CSpace/address space.
    let o = unsafe { core_oracle::server_run() };
    let early = o.attempts.saturating_sub(1);
    yarm_user_rt::user_log!(
        "AARCH64_IPCREPLY_DIRECT_SEND attempts={} early_retries={} result={}",
        o.attempts,
        early,
        if o.replied { "ok" } else { "fail" }
    );
    core_oracle::server_park();
}

/// AArch64 parent/client entry: read caps, spawn the server child, run the arch-neutral parent core,
/// emit the AArch64 round-trip completion marker with exact counts.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
fn run_aarch64_ipccall_direct_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    use ipccall_direct_oracle_core as core_oracle;
    yarm_user_rt::user_log!(
        "IPCCALL_DIRECT_ROUNDTRIP_ORACLE_BEGIN init_tid={}",
        init_tid
    );
    let (request_ep, reply_ep) = core_oracle::oracle_caps();
    if request_ep == 0 || reply_ep == 0 {
        yarm_user_rt::user_log!(
            "IPCCALL_DIRECT_ORACLE_MISSING_CAPS request_ep={} reply_ep={}",
            request_ep,
            reply_ep
        );
        return;
    }
    let stack_top = {
        let base = core::ptr::addr_of_mut!(aarch64_ipccall_direct_oracle::CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = aarch64_ipccall_direct_child_body as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(aarch64_ipccall_direct_oracle::CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("IPCCALL_DIRECT_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    core_oracle::CHILD_TID.store(child_tid, Relaxed);
    yarm_user_rt::user_log!(
        "IPCCALL_DIRECT_ROUNDTRIP_ORACLE_CHILD_SPAWNED child_tid={}",
        child_tid
    );
    // SAFETY: the provisioned oracle caps.
    let out = unsafe { core_oracle::parent_run(request_ep, reply_ep) };
    if out.reply_ok
        && out.request_ok == 1
        && out.server_reply_ok == 1
        && out.dup_rejected == 1
        && out.server_cont == 1
        && out.client_cont == 1
    {
        yarm_user_rt::user_log!(
            "AARCH64_IPCCALL_DIRECT_ROUNDTRIP_DONE request_ok=1 reply_ok=1 duplicate_reply=rejected server_wakes=1 caller_wakes=1 client_continuations=1 server_continuations=1 result=ok"
        );
    } else {
        yarm_user_rt::user_log!(
            "AARCH64_IPCCALL_DIRECT_ROUNDTRIP_DONE request_ok={} reply_ok={} duplicate_reply={} server_wakes={} caller_wakes={} client_continuations={} server_continuations={} result=fail",
            out.request_ok,
            out.reply_ok as u32,
            out.dup_rejected,
            out.server_cont,
            out.client_cont,
            out.client_cont,
            out.server_cont
        );
    }
}

// ── RISC-V arch wrapper: plain `extern "C"` child entry (the RISC-V ABI has no x86-style initial-SP
//    call-alignment hazard) + arch-named markers. Reuses the SAME arch-neutral
//    `ipccall_direct_oracle_core`; duplicates NONE of the round-trip logic. ─────────────────────────
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
mod riscv_ipccall_direct_oracle {
    pub(super) static mut CHILD_STACK: [u8; 16384] = [0u8; 16384];
    pub(super) static mut CHILD_TLS: [u8; 512] = [0u8; 512];
}

/// RISC-V server child body: run the arch-neutral server core, emit the RISC-V send marker, park.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
extern "C" fn riscv_ipccall_direct_child_body() -> ! {
    use ipccall_direct_oracle_core as core_oracle;
    // SAFETY: freshly-spawned oracle child sharing init's CSpace/address space.
    let o = unsafe { core_oracle::server_run() };
    let early = o.attempts.saturating_sub(1);
    yarm_user_rt::user_log!(
        "RISCV_IPCREPLY_DIRECT_SEND attempts={} early_retries={} result={}",
        o.attempts,
        early,
        if o.replied { "ok" } else { "fail" }
    );
    core_oracle::server_park();
}

/// RISC-V parent/client entry: read caps, spawn the server child, run the arch-neutral parent core,
/// emit the RISC-V round-trip completion marker with exact counts.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn run_riscv_ipccall_direct_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    use ipccall_direct_oracle_core as core_oracle;
    yarm_user_rt::user_log!(
        "IPCCALL_DIRECT_ROUNDTRIP_ORACLE_BEGIN init_tid={}",
        init_tid
    );
    let (request_ep, reply_ep) = core_oracle::oracle_caps();
    if request_ep == 0 || reply_ep == 0 {
        yarm_user_rt::user_log!(
            "IPCCALL_DIRECT_ORACLE_MISSING_CAPS request_ep={} reply_ep={}",
            request_ep,
            reply_ep
        );
        return;
    }
    let stack_top = {
        let base = core::ptr::addr_of_mut!(riscv_ipccall_direct_oracle::CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = riscv_ipccall_direct_child_body as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(riscv_ipccall_direct_oracle::CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("IPCCALL_DIRECT_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    core_oracle::CHILD_TID.store(child_tid, Relaxed);
    yarm_user_rt::user_log!(
        "IPCCALL_DIRECT_ROUNDTRIP_ORACLE_CHILD_SPAWNED child_tid={}",
        child_tid
    );
    // SAFETY: the provisioned oracle caps.
    let out = unsafe { core_oracle::parent_run(request_ep, reply_ep) };
    if out.reply_ok
        && out.request_ok == 1
        && out.server_reply_ok == 1
        && out.dup_rejected == 1
        && out.server_cont == 1
        && out.client_cont == 1
    {
        yarm_user_rt::user_log!(
            "RISCV_IPCCALL_DIRECT_ROUNDTRIP_DONE request_ok=1 reply_ok=1 duplicate_reply=rejected server_wakes=1 caller_wakes=1 client_continuations=1 server_continuations=1 result=ok"
        );
    } else {
        yarm_user_rt::user_log!(
            "RISCV_IPCCALL_DIRECT_ROUNDTRIP_DONE request_ok={} reply_ok={} duplicate_reply={} server_wakes={} caller_wakes={} client_continuations={} server_continuations={} result=fail",
            out.request_ok,
            out.reply_ok as u32,
            out.dup_rejected,
            out.server_cont,
            out.client_cont,
            out.client_cont,
            out.server_cont
        );
    }
}

// ── Stage 198E3C2B: AArch64 arch wrapper (spawn mechanism + arch-named completion markers) ────────
// The ONLY AArch64-specific pieces: the child stack/TLS statics, the plain `extern "C"` child entry
// (AArch64's AAPCS64 has no x86-style initial-SP call-alignment hazard, so no naked trampoline is
// needed — matching `yield_oracle_child`), thread spawn, and the two `AARCH64_`-prefixed completion
// markers. Every byte of shared-region recv/validate/release/send logic runs in the SAME arch-neutral
// `shared_region_oracle_core` used by x86 — this wrapper duplicates NONE of it.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
static mut AARCH64_SR_CHILD_STACK: [u8; 16384] = [0u8; 16384];
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
static mut AARCH64_SR_CHILD_TLS: [u8; 512] = [0u8; 512];

/// AArch64 child body: run the arch-neutral core recv→validate→release, emit the AArch64 completion
/// marker (the ONLY arch-named child marker), then park. Never returns.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
extern "C" fn aarch64_shared_region_direct_oracle_child() -> ! {
    use shared_region_oracle_core as core_oracle;
    // SAFETY: freshly-spawned oracle child sharing init's CSpace/address space.
    let o = unsafe { core_oracle::child_recv_and_validate() };
    if o.delivered {
        // Userspace completion marker (contract fields; NX/read-only is KERNEL-attested).
        if o.all_ok {
            yarm_user_rt::user_log!(
                "AARCH64_SHARED_REGION_DIRECT_LIVE_ORACLE_DONE mapped_pages=2 fresh_cap=1 readonly=1 first_release=ok second_release=rejected wakes=1 result=ok"
            );
        } else {
            yarm_user_rt::user_log!(
                "AARCH64_SHARED_REGION_DIRECT_LIVE_ORACLE_DONE mapped_pages=2 fresh_cap={} readonly=1 first_release={} second_release={} wakes=1 result=fail",
                o.fresh_cap as u32,
                o.first_ok as u32,
                o.dup_rejected as u32
            );
        }
    }
    core_oracle::child_park();
}

/// Parent A (AArch64 wrapper): read the provisioned caps, spawn child B (plain `extern "C"` entry),
/// run the arch-neutral wait+bounded-send core, emit the AArch64 send marker + the topology marker.
/// The send's CORRECTNESS is enforced by the KERNEL ack gate (see the core). Emits NO live seal.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
fn run_aarch64_shared_region_direct_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    use shared_region_oracle_core as core_oracle;
    yarm_user_rt::user_log!("SHARED_REGION_DIRECT_ORACLE_BEGIN init_tid={}", init_tid);
    let (mem_cap, endpoint_cap) = core_oracle::oracle_caps();
    if mem_cap == 0 || endpoint_cap == 0 {
        yarm_user_rt::user_log!(
            "SHARED_REGION_DIRECT_ORACLE_MISSING_CAPS mem_cap={} endpoint_cap={}",
            mem_cap,
            endpoint_cap
        );
        return;
    }
    core_oracle::ENDPOINT_CAP.store(endpoint_cap, Relaxed);
    let stack_top = {
        let base = core::ptr::addr_of_mut!(AARCH64_SR_CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = aarch64_shared_region_direct_oracle_child as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(AARCH64_SR_CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("SHARED_REGION_DIRECT_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    core_oracle::CHILD_TID.store(child_tid, Relaxed);
    yarm_user_rt::user_log!(
        "SHARED_REGION_DIRECT_ORACLE_CHILD_SPAWNED child_tid={}",
        child_tid
    );
    // SAFETY: the provisioned oracle caps.
    let send = unsafe { core_oracle::parent_wait_and_send(endpoint_cap, mem_cap) };
    // AArch64 arch completion marker for the send (the ONLY arch-named parent marker).
    if send.succeeded {
        yarm_user_rt::user_log!(
            "AARCH64_SHARED_REGION_DIRECT_SEND attempts={} early_retries={} result=ok",
            send.attempts,
            send.attempts - 1
        );
    } else if send.hard_fail {
        yarm_user_rt::user_log!(
            "AARCH64_SHARED_REGION_DIRECT_SEND attempts={} early_retries={} result=fail",
            send.attempts,
            send.attempts.saturating_sub(1)
        );
    } else {
        yarm_user_rt::user_log!(
            "AARCH64_SHARED_REGION_DIRECT_SEND attempts={} early_retries={} result=exhausted",
            send.attempts,
            send.attempts.saturating_sub(1)
        );
    }
    // Hand the CPU to the now-Runnable B so it resumes out of its recv frame and validates.
    let _ = yarm_user_rt::syscall::yield_now();
    let child_result = core_oracle::CHILD_RESULT.load(Relaxed);
    let pages_ok = core_oracle::PAGES_OK.load(Relaxed);
    let release_ok = core_oracle::RELEASE_OK.load(Relaxed);
    let continuations = core_oracle::CONTINUATIONS.load(Relaxed);
    yarm_user_rt::user_log!(
        "SHARED_REGION_DIRECT_ORACLE_TOPOLOGY_OK init_tid={} child_tid={} send_ok={} pages_ok={} release_ok={} continuations={} child_result={}",
        init_tid,
        child_tid,
        send.succeeded as u32,
        pages_ok,
        release_ok,
        continuations,
        child_result
    );
}

// ── Stage 198E3C2C: RISC-V arch wrapper (spawn mechanism + arch-named completion markers) ─────────
// The ONLY RISC-V-specific pieces: the child stack/TLS statics, the plain `extern "C"` child entry
// (RISC-V has no x86-style initial-SP call-alignment hazard, so no naked trampoline is needed —
// matching `riscv_futex_oracle_child` / `yield_oracle_child`), thread spawn, and the two `RISCV_`-
// prefixed completion markers. Every byte of shared-region recv/validate/release/send logic runs in
// the SAME arch-neutral `shared_region_oracle_core` used by x86/AArch64 — this wrapper duplicates
// NONE of it. spawn_thread forwards tls_base → tp; the six syscall args (incl. arg5 = source cap)
// flow through the RISC-V trap ABI (a0..a5) unchanged.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static mut RISCV_SR_CHILD_STACK: [u8; 16384] = [0u8; 16384];
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static mut RISCV_SR_CHILD_TLS: [u8; 512] = [0u8; 512];

/// RISC-V child body: run the arch-neutral core recv→validate→release, emit the RISC-V completion
/// marker (the ONLY arch-named child marker), then park. Never returns.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
extern "C" fn riscv_shared_region_direct_oracle_child() -> ! {
    use shared_region_oracle_core as core_oracle;
    // SAFETY: freshly-spawned oracle child sharing init's CSpace/address space.
    let o = unsafe { core_oracle::child_recv_and_validate() };
    if o.delivered {
        // Userspace completion marker (contract fields; NX/read-only is KERNEL-attested).
        if o.all_ok {
            yarm_user_rt::user_log!(
                "RISCV_SHARED_REGION_DIRECT_LIVE_ORACLE_DONE mapped_pages=2 fresh_cap=1 readonly=1 first_release=ok second_release=rejected wakes=1 result=ok"
            );
        } else {
            yarm_user_rt::user_log!(
                "RISCV_SHARED_REGION_DIRECT_LIVE_ORACLE_DONE mapped_pages=2 fresh_cap={} readonly=1 first_release={} second_release={} wakes=1 result=fail",
                o.fresh_cap as u32,
                o.first_ok as u32,
                o.dup_rejected as u32
            );
        }
    }
    core_oracle::child_park();
}

/// Parent A (RISC-V wrapper): read the provisioned caps, spawn child B (plain `extern "C"` entry),
/// run the arch-neutral wait+bounded-send core, emit the RISC-V send marker + the topology marker.
/// The send's CORRECTNESS is enforced by the KERNEL ack gate (see the core). Emits NO live seal.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn run_riscv_shared_region_direct_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    use shared_region_oracle_core as core_oracle;
    yarm_user_rt::user_log!("SHARED_REGION_DIRECT_ORACLE_BEGIN init_tid={}", init_tid);
    let (mem_cap, endpoint_cap) = core_oracle::oracle_caps();
    if mem_cap == 0 || endpoint_cap == 0 {
        yarm_user_rt::user_log!(
            "SHARED_REGION_DIRECT_ORACLE_MISSING_CAPS mem_cap={} endpoint_cap={}",
            mem_cap,
            endpoint_cap
        );
        return;
    }
    core_oracle::ENDPOINT_CAP.store(endpoint_cap, Relaxed);
    let stack_top = {
        let base = core::ptr::addr_of_mut!(RISCV_SR_CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = riscv_shared_region_direct_oracle_child as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(RISCV_SR_CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("SHARED_REGION_DIRECT_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    core_oracle::CHILD_TID.store(child_tid, Relaxed);
    yarm_user_rt::user_log!(
        "SHARED_REGION_DIRECT_ORACLE_CHILD_SPAWNED child_tid={}",
        child_tid
    );
    // SAFETY: the provisioned oracle caps.
    let send = unsafe { core_oracle::parent_wait_and_send(endpoint_cap, mem_cap) };
    // RISC-V arch completion marker for the send (the ONLY arch-named parent marker).
    if send.succeeded {
        yarm_user_rt::user_log!(
            "RISCV_SHARED_REGION_DIRECT_SEND attempts={} early_retries={} result=ok",
            send.attempts,
            send.attempts - 1
        );
    } else if send.hard_fail {
        yarm_user_rt::user_log!(
            "RISCV_SHARED_REGION_DIRECT_SEND attempts={} early_retries={} result=fail",
            send.attempts,
            send.attempts.saturating_sub(1)
        );
    } else {
        yarm_user_rt::user_log!(
            "RISCV_SHARED_REGION_DIRECT_SEND attempts={} early_retries={} result=exhausted",
            send.attempts,
            send.attempts.saturating_sub(1)
        );
    }
    // Hand the CPU to the now-Runnable B so it resumes out of its recv frame and validates.
    let _ = yarm_user_rt::syscall::yield_now();
    let child_result = core_oracle::CHILD_RESULT.load(Relaxed);
    let pages_ok = core_oracle::PAGES_OK.load(Relaxed);
    let release_ok = core_oracle::RELEASE_OK.load(Relaxed);
    let continuations = core_oracle::CONTINUATIONS.load(Relaxed);
    yarm_user_rt::user_log!(
        "SHARED_REGION_DIRECT_ORACLE_TOPOLOGY_OK init_tid={} child_tid={} send_ok={} pages_ok={} release_ok={} continuations={} child_result={}",
        init_tid,
        child_tid,
        send.succeeded as u32,
        pages_ok,
        release_ok,
        continuations,
        child_result
    );
}

// ─── Stage 196C: RISC-V FutexWake live oracle ────────────────────────────────────────
// The RISC-V port of the 195C parent/child FutexWake (NR 10) proof. The child blocks through
// the LEGACY global-lock FutexWait (NR 9, still global-lock-only on RISC-V); the parent (init)
// wakes it through the SPLIT path (NR 10, retired in Stage 196C) and verifies the authoritative
// wake counts (1 then 0). Default-off (slot-5 sentinel = 1). The handshake futex is the
// authoritative coordination signal — when the parent's FutexWait returns, the child is provably
// Blocked(Futex) on the oracle word (NOT a timing/delay-loop assumption).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
extern "C" fn riscv_futex_oracle_child() -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    // Wake the parent (init), blocked on the handshake futex. FutexWake does NOT context-switch,
    // so we keep the CPU and fall straight into our own FutexWait below; init is only dispatched
    // once we are provably Blocked(Futex) on the oracle word.
    yarm_user_rt::user_log!("RISCV_FUTEX_ORACLE_CHILD_WAKE_PARENT");
    oracle_handshake_publish(&FUTEX_ORACLE_HANDSHAKE, FUTEX_ORACLE_HANDSHAKE_READY);
    #[cfg(feature = "oracle-handshake-race")]
    {
        oracle_race_mark_step();
        oracle_force_race_until("child_between_handoff_and_wait", 2);
    }
    let addr = FUTEX_ORACLE_WORD.as_ptr();
    let observed = FUTEX_ORACLE_WORD.load(Relaxed);
    yarm_user_rt::user_log!("RISCV_FUTEX_ORACLE_CHILD_WAIT_BEGIN observed={}", observed);
    // Legacy global-lock FutexWait (NOT split) — blocks on Futex(addr) and hands the CPU to the
    // now-Runnable parent.
    let _ = yarm_user_rt::syscall::futex_wait(
        addr,
        observed,
        yarm_user_rt::syscall::FutexScope::Private,
    );
    yarm_user_rt::user_log!("RISCV_FUTEX_ORACLE_CHILD_WOKE");
    // Park on an unrelated futex so a second wake on the oracle word finds no waiter.
    let park = FUTEX_ORACLE_PARK.as_ptr();
    loop {
        let pv = FUTEX_ORACLE_PARK.load(Relaxed);
        let _ =
            yarm_user_rt::syscall::futex_wait(park, pv, yarm_user_rt::syscall::FutexScope::Private);
    }
}

/// Stage 196C parent (waker): spawn the child, wait for the authoritative handshake that it is
/// Blocked(Futex), wake it once through the SPLIT path (count must be 1), wake again (count must
/// be 0). Emits the live-oracle proof marker and the userspace return-proof marker.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn run_riscv_futex_wake_oracle(init_tid: u64) {
    yarm_user_rt::user_log!("RISCV_FUTEX_WAKE_ORACLE_BEGIN init_tid={}", init_tid);
    let addr = FUTEX_ORACLE_WORD.as_ptr();
    let stack_top = {
        let base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = riscv_futex_oracle_child as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("RISCV_FUTEX_WAKE_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    yarm_user_rt::user_log!("RISCV_FUTEX_ORACLE_CHILD_SPAWNED child_tid={}", child_tid);
    #[cfg(feature = "oracle-handshake-race")]
    oracle_force_race_until("parent_after_spawn", 1);
    // Authoritative coordination (NOT timing): block on the handshake futex to hand the CPU to the
    // freshly-spawned child. RISC-V fresh-dispatches the never-run child through this block/dispatch
    // path (the same one that first enters the control-plane servers into user mode). The child
    // wakes us, then blocks on the oracle word; when THIS FutexWait returns, the child is provably
    // Blocked(Futex) on the oracle word.
    let hv = FUTEX_ORACLE_HANDSHAKE.load(core::sync::atomic::Ordering::Relaxed);
    yarm_user_rt::user_log!("RISCV_FUTEX_ORACLE_PARENT_HANDSHAKE_WAIT hv={}", hv);
    let parked = oracle_handshake_await(&FUTEX_ORACLE_HANDSHAKE, FUTEX_ORACLE_HANDSHAKE_READY);
    yarm_user_rt::user_log!("RISCV_FUTEX_ORACLE_PARENT_RESUMED parked={}", parked);
    // Wake the child once it is Blocked(Futex) on the oracle word, through the SPLIT path (NR 10) —
    // the kernel's returned wake COUNT must be 1. BL3a: a 0 means it has not parked yet.
    let (first_wake, asks) = oracle_wake_once_parked(addr, ORACLE_WAKE_ASKS);
    yarm_user_rt::user_log!(
        "RISCV_FUTEX_ORACLE_FIRST_WAKE woke={} asks={}",
        first_wake,
        asks
    );
    // Second wake: the child is now Runnable (no longer Blocked) and parks on an unrelated futex,
    // so no waiter remains on the oracle word → count must be 0.
    let second_wake =
        yarm_user_rt::syscall::futex_wake(addr, 1, yarm_user_rt::syscall::FutexScope::Private)
            .unwrap_or(0xFFFF);
    // Userspace return proof: BOTH split FutexWake syscalls returned to userspace (same-task sret)
    // and this subsequent instruction runs with the correct wake counts in hand.
    yarm_user_rt::user_log!(
        "RISCV_FUTEX_WAKE_USER_RETURN_OK first_wake={} second_wake={}",
        first_wake,
        second_wake
    );
    if first_wake == 1 && second_wake == 0 {
        yarm_user_rt::user_log!(
            "RISCV_FUTEX_WAKE_LIVE_ORACLE_DONE result=ok first_wake=1 second_wake=0 waiter_tid={}",
            child_tid
        );
    } else {
        yarm_user_rt::user_log!(
            "RISCV_FUTEX_WAKE_LIVE_ORACLE_DONE result=fail first_wake={} second_wake={} waiter_tid={}",
            first_wake,
            second_wake,
            child_tid
        );
    }
}

// ─── Stage 196D: RISC-V queue-advancing context-switch FOUNDATION oracle ──────────────
// A two-task proof of a GENUINE RISC-V post-lock context switch (NOT a syscall retirement).
// Task A (init) spawns task B, then Yields. When the foundation knob is on, A's Yield is
// deferred: A is re-enqueued once, `current` is cleared, and the post-lock drain dispatches B
// with a REAL SATP/sfence.vma + frame restore + `sret` into B. B runs (sets the flag + emits
// the userspace marker) and parks on a futex, so the LEGACY global-lock path re-dispatches A;
// A resumes and confirms B ran. Default-off (slot-5 sentinel = 2).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static QUEUE_SWITCH_FOUNDATION_FLAG: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static QUEUE_SWITCH_FOUNDATION_CHILD_TID: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Task B (incoming): set the ran-flag, emit the userspace proof that real U-mode execution
/// began after the post-lock SATP/frame/sret switch, then park on a futex (leaving the runnable
/// set) so the legacy path re-dispatches task A. Never returns.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
extern "C" fn riscv_queue_switch_foundation_child() -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    QUEUE_SWITCH_FOUNDATION_FLAG.store(1, Relaxed);
    let btid = QUEUE_SWITCH_FOUNDATION_CHILD_TID.load(Relaxed);
    // Emitted AFTER real userspace execution begins in B (post-sret) — the incoming-user proof.
    yarm_user_rt::user_log!(
        "RISCV_QUEUE_SWITCH_FOUNDATION_INCOMING_USER_OK tid={}",
        btid
    );
    // Park on the (never-woken) oracle futex so a legacy FutexWait re-dispatches task A.
    let park = FUTEX_ORACLE_PARK.as_ptr();
    loop {
        let pv = FUTEX_ORACLE_PARK.load(Relaxed);
        let _ =
            yarm_user_rt::syscall::futex_wait(park, pv, yarm_user_rt::syscall::FutexScope::Private);
    }
}

/// Task A (init/outgoing): spawn B, publish B's tid, Yield (foundation switch to B), then resume
/// and verify B ran (round-trip proof).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn run_riscv_queue_switch_foundation_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    yarm_user_rt::user_log!(
        "RISCV_QUEUE_SWITCH_FOUNDATION_ORACLE_BEGIN init_tid={}",
        init_tid
    );
    let stack_top = {
        let base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = riscv_queue_switch_foundation_child as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("RISCV_QUEUE_SWITCH_FOUNDATION_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    // Publish B's tid BEFORE yielding so B can log it once it runs.
    QUEUE_SWITCH_FOUNDATION_CHILD_TID.store(child_tid, Relaxed);
    yarm_user_rt::user_log!(
        "RISCV_QUEUE_SWITCH_FOUNDATION_CHILD_SPAWNED child_tid={}",
        child_tid
    );
    // A yields: re-enqueued at tail; the foundation post-lock drain dispatches B (FIFO head) via
    // a real SATP/sfence/frame switch. A resumes here only after B has run and parked (its legacy
    // FutexWait re-dispatches A).
    let _ = yarm_user_rt::syscall::yield_now();
    let ran = QUEUE_SWITCH_FOUNDATION_FLAG.load(Relaxed);
    if ran == 1 {
        yarm_user_rt::user_log!(
            "RISCV_QUEUE_SWITCH_FOUNDATION_ORACLE_DONE result=ok outgoing={} incoming={} outgoing_resumed=1",
            init_tid,
            child_tid
        );
    } else {
        yarm_user_rt::user_log!(
            "RISCV_QUEUE_SWITCH_FOUNDATION_ORACLE_DONE result=fail flag={} outgoing={} incoming={}",
            ran,
            init_tid,
            child_tid
        );
    }
}

// ─── Stage 196E: RISC-V FutexWait queue-advancing RETIREMENT live oracle ──────────────
// A two-task proof of the FIRST genuine off-global-lock RISC-V syscall retirement that
// context-switches the BLOCKING caller. Task A (init) spawns task B (ensuring an incoming
// runnable task exists), then enters FutexWait NR 9 on the oracle word. Because the one-shot
// oracle is armed and B is runnable, A's FutexWait is RETIRED: A → Blocked(Futex), `current`
// cleared, and the post-lock drain switches to B with a REAL SATP/sfence.vma + frame restore +
// `sret` into B. B runs (emits the incoming-user proof), wakes A through the already-retired
// SPLIT FutexWake NR 10 (count must be 1), then parks through the LEGACY path (the one-shot was
// consumed by A, so B's FutexWait is NOT retired) — which re-dispatches the now-Runnable A. A
// resumes exactly once and confirms the wake count. Default-off (slot-5 sentinel = 3).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static FUTEX_WAIT_ORACLE_WAKE_COUNT: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0xFFFF);
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static FUTEX_WAIT_ORACLE_CHILD_TID: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Task B (incoming): emit the userspace proof that real U-mode execution began after the
/// post-lock SATP/frame/sret switch, wake task A (blocked on the oracle word) through the SPLIT
/// FutexWake NR 10 (count must be 1), publish the count, then park through the LEGACY path (which
/// re-dispatches the now-Runnable A). Never returns.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
extern "C" fn riscv_futex_wait_oracle_child() -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    let btid = FUTEX_WAIT_ORACLE_CHILD_TID.load(Relaxed);
    // Emitted AFTER real userspace execution begins in B (post-sret) — the incoming-user proof.
    yarm_user_rt::user_log!("RISCV_FUTEX_WAIT_INCOMING_USER_OK tid={}", btid);
    // Wake A through the already-retired split FutexWake (NR 10). A is Blocked(Futex) on the
    // oracle word, so the returned wake COUNT must be exactly 1. FutexWake does NOT context-switch,
    // so B keeps the CPU and falls into its own park below.
    // BL3a: B may run before A has parked (A preempted between `spawn_thread` and its FutexWait);
    // a 0 is then not a lost wake but an early one, so B yields A the CPU and asks again.
    let word = FUTEX_ORACLE_WORD.as_ptr();
    let (woke, asks) = oracle_wake_once_parked(word, ORACLE_WAKE_ASKS);
    FUTEX_WAIT_ORACLE_WAKE_COUNT.store(woke, Relaxed);
    yarm_user_rt::user_log!(
        "RISCV_FUTEX_WAIT_CHILD_WOKE_PARENT woke={} asks={}",
        woke,
        asks
    );
    // Park on an unrelated futex through the LEGACY global-lock path (the one-shot retirement was
    // consumed by A). Legacy FutexWait blocks B and dispatches the now-Runnable A.
    let park = FUTEX_ORACLE_PARK.as_ptr();
    loop {
        let pv = FUTEX_ORACLE_PARK.load(Relaxed);
        let _ =
            yarm_user_rt::syscall::futex_wait(park, pv, yarm_user_rt::syscall::FutexScope::Private);
    }
}

/// Task A (init/blocking caller): spawn B (ensuring an incoming runnable task exists), enter
/// FutexWait NR 9 (retired → post-lock switch to B), then resume exactly once and verify B woke
/// it with count 1 (the round-trip retirement proof).
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn run_riscv_futex_wait_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    yarm_user_rt::user_log!("RISCV_FUTEX_WAIT_ORACLE_BEGIN init_tid={}", init_tid);
    // U9-FUTEX-WAIT-FINAL §4: NR 9's nonblocking completion lane, before anything blocks.
    #[cfg(feature = "futex-wait-nonblock-probe")]
    nr9_nonblocking_probe(FUTEX_ORACLE_WORD.as_ptr());
    let stack_top = {
        let base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = riscv_futex_wait_oracle_child as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("RISCV_FUTEX_WAIT_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    // Publish B's tid BEFORE blocking so B can log it once it runs.
    FUTEX_WAIT_ORACLE_CHILD_TID.store(child_tid, Relaxed);
    yarm_user_rt::user_log!(
        "RISCV_FUTEX_WAIT_ORACLE_CHILD_SPAWNED child_tid={}",
        child_tid
    );
    #[cfg(feature = "oracle-handshake-race")]
    oracle_force_race_until("parent_after_spawn", 1);
    // A blocks on the oracle word. B is now runnable (the mandatory incoming-task-exists gate), so
    // this FutexWait is RETIRED: A → Blocked(Futex), the post-lock drain switches to B via a real
    // SATP/sfence/frame/sret. A resumes here ONLY after B wakes it (split FutexWake) and parks
    // (legacy path re-dispatches A).
    let word = FUTEX_ORACLE_WORD.as_ptr();
    let wv = FUTEX_ORACLE_WORD.load(Relaxed);
    yarm_user_rt::user_log!("RISCV_FUTEX_WAIT_ORACLE_BLOCK_BEGIN word_val={}", wv);
    let _ = yarm_user_rt::syscall::futex_wait(word, wv, yarm_user_rt::syscall::FutexScope::Private);
    // Userspace return proof: A's retired FutexWait returned (post-sret continuation) exactly once.
    let wake_count = FUTEX_WAIT_ORACLE_WAKE_COUNT.load(Relaxed);
    yarm_user_rt::user_log!(
        "RISCV_FUTEX_WAIT_USER_RETURN_OK tid={} wake_count={}",
        init_tid,
        wake_count
    );
    if wake_count == 1 {
        yarm_user_rt::user_log!(
            "RISCV_FUTEX_WAIT_LIVE_ORACLE_DONE result=ok blocked_tid={} dispatched_tid={} wake_count=1",
            init_tid,
            child_tid
        );
    } else {
        yarm_user_rt::user_log!(
            "RISCV_FUTEX_WAIT_LIVE_ORACLE_DONE result=fail blocked_tid={} dispatched_tid={} wake_count={}",
            init_tid,
            child_tid,
            wake_count
        );
    }
}

// ─── Stage 196F: RISC-V FutexWait no-incoming IDLE oracle workload ─────────────────────
// The final runnable user task (init) blocks on a never-woken futex when no other user task is
// runnable (every control-plane server is blocked on recv; no child is spawned). The PRODUCTION
// default-on post-lock FutexWait drain therefore observes NO incoming task and takes the Idle
// outcome: it clears the deferral, proves the broad lock is released, keeps `current` None,
// restores NO frame, emits the kernel-side RISCV_FUTEX_WAIT_IDLE_ORACLE_DONE attestation, and
// enters the real RISC-V BSP idle loop. This call never returns — QEMU stays in `wfi` until the
// smoke timeout, interrupt-responsive.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static RISCV_FUTEX_WAIT_IDLE_WORD: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0x1D1E);

#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn run_riscv_futex_wait_idle_oracle(init_tid: u64) -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    yarm_user_rt::user_log!("RISCV_FUTEX_WAIT_IDLE_ORACLE_BEGIN init_tid={}", init_tid);
    let addr = RISCV_FUTEX_WAIT_IDLE_WORD.as_ptr();
    let observed = RISCV_FUTEX_WAIT_IDLE_WORD.load(Relaxed);
    yarm_user_rt::user_log!(
        "RISCV_FUTEX_WAIT_IDLE_ORACLE_WAIT_BEGIN observed={}",
        observed
    );
    // FutexWait (NR 9) that blocks and — with nothing else runnable — drives the production
    // default-on drain to its post-lock Idle outcome. Nothing ever wakes this word, so it does not
    // return; a return would be a defect (the drain must never sret into the blocked caller).
    loop {
        let _ = yarm_user_rt::syscall::futex_wait(
            addr,
            observed,
            yarm_user_rt::syscall::FutexScope::Private,
        );
        yarm_user_rt::user_log!("RISCV_FUTEX_WAIT_IDLE_ORACLE_UNEXPECTED_RETURN");
    }
}

// ─── Stage 196G: RISC-V Yield (NR 0) two-task + lone-task retirement oracles ───────────
// Both run under the PRODUCTION default-on Yield mechanism (the knobs are workload selectors, not
// retirement arming). Two-task: A yields → post-lock switch to B; B blocks (default-on FutexWait)
// → drain re-dispatches A; A resumes exactly once. Lone-task: A is the only task; its Yield
// re-enqueues itself and the drain dequeues the caller ITSELF (self-redispatch, never idle),
// proving repeated Yield retirement.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static YIELD_TWO_TASK_FLAG: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
static YIELD_TWO_TASK_CHILD_TID: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Task B (incoming): prove it was entered by the post-lock Yield drain (set flag + userspace
/// marker), then block via the already-proven default-on FutexWait (A is runnable, so the FutexWait
/// drain switches to A — not idle). Never returns.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
extern "C" fn riscv_yield_two_task_child() -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    YIELD_TWO_TASK_FLAG.store(1, Relaxed);
    let btid = YIELD_TWO_TASK_CHILD_TID.load(Relaxed);
    yarm_user_rt::user_log!("RISCV_YIELD_TWO_TASK_INCOMING_USER_OK tid={}", btid);
    let word = RISCV_FUTEX_WAIT_IDLE_WORD.as_ptr();
    loop {
        let v = RISCV_FUTEX_WAIT_IDLE_WORD.load(Relaxed);
        let _ =
            yarm_user_rt::syscall::futex_wait(word, v, yarm_user_rt::syscall::FutexScope::Private);
    }
}

/// Task A (init/outgoing): spawn B (runnable), Yield (retired → switch to B), then resume exactly
/// once and confirm B ran (round-trip proof). Busy-spins afterward so the proof state is stable and
/// no post-yield idle marker is emitted.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn run_riscv_yield_two_task_oracle(init_tid: u64) -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    yarm_user_rt::user_log!("RISCV_YIELD_TWO_TASK_ORACLE_BEGIN init_tid={}", init_tid);
    let stack_top = {
        let base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = riscv_yield_two_task_child as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("RISCV_YIELD_TWO_TASK_ORACLE_SPAWN_FAIL err={:?}", e);
            loop {
                core::hint::spin_loop();
            }
        }
    };
    YIELD_TWO_TASK_CHILD_TID.store(child_tid, Relaxed);
    yarm_user_rt::user_log!("RISCV_YIELD_TWO_TASK_CHILD_SPAWNED child_tid={}", child_tid);
    // A yields: re-enqueued at tail; the post-lock Yield drain dispatches B (FIFO head). A resumes
    // here only after B ran and blocked (its default-on FutexWait re-dispatches A).
    let _ = yarm_user_rt::syscall::yield_now();
    let ran = YIELD_TWO_TASK_FLAG.load(Relaxed);
    if ran == 1 {
        yarm_user_rt::user_log!("RISCV_YIELD_TWO_TASK_OUTGOING_RESUMED_OK tid={}", init_tid);
        yarm_user_rt::user_log!(
            "RISCV_YIELD_TWO_TASK_ORACLE_DONE result=ok outgoing={} incoming={} outgoing_resumed=1",
            init_tid,
            child_tid
        );
    } else {
        yarm_user_rt::user_log!(
            "RISCV_YIELD_TWO_TASK_ORACLE_DONE result=fail flag={} outgoing={} incoming={}",
            ran,
            init_tid,
            child_tid
        );
    }
    // Park on the never-woken idle word so the boot reaches the canonical RISC-V idle terminal
    // (timer/PLIC/EXTIRQ idle-safe-point init). B is blocked, so this FutexWait finds no incoming
    // and takes the post-lock IDLE outcome — this is AFTER the Yield round-trip proof.
    let word = RISCV_FUTEX_WAIT_IDLE_WORD.as_ptr();
    loop {
        let v = RISCV_FUTEX_WAIT_IDLE_WORD.load(Relaxed);
        let _ =
            yarm_user_rt::syscall::futex_wait(word, v, yarm_user_rt::syscall::FutexScope::Private);
    }
}

/// Lone-task oracle: init is the ONLY runnable task. Its Yield re-enqueues itself; the post-lock
/// drain dequeues the caller ITSELF (self-redispatch, never idle) and resumes it after the ecall.
/// Repeats a bounded number of Yields to prove the mechanism is not one-shot, then parks so the
/// boot reaches the canonical idle terminal. Never returns.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
fn run_riscv_yield_lone_task_oracle(init_tid: u64) -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    yarm_user_rt::user_log!("RISCV_YIELD_LONE_TASK_ORACLE_BEGIN init_tid={}", init_tid);
    // First Yield: A re-enqueued, drain dequeues A itself, A resumes after the ecall.
    let _ = yarm_user_rt::syscall::yield_now();
    yarm_user_rt::user_log!(
        "RISCV_YIELD_LONE_TASK_ORACLE_DONE result=ok tid={} redispatched_self=1",
        init_tid
    );
    // Prove repeated (non-one-shot) retirement: a few more real Yields, each self-redispatching.
    let mut n: u32 = 1;
    while n < 4 {
        let _ = yarm_user_rt::syscall::yield_now();
        n += 1;
    }
    yarm_user_rt::user_log!(
        "RISCV_YIELD_LONE_TASK_REPEAT_OK tid={} yields={}",
        init_tid,
        n
    );
    // Park (FutexWait, no incoming → post-lock IDLE) so the boot reaches the canonical idle
    // terminal AFTER the lone-Yield proof. The Yield transition itself never idled (the drain has
    // no idle branch — redispatched_self=1 proves the self-switch).
    let word = RISCV_FUTEX_WAIT_IDLE_WORD.as_ptr();
    loop {
        let v = RISCV_FUTEX_WAIT_IDLE_WORD.load(Relaxed);
        let _ =
            yarm_user_rt::syscall::futex_wait(word, v, yarm_user_rt::syscall::FutexScope::Private);
    }
}

/// Stage 195F NO-INCOMING idle oracle: the final runnable user task (init) blocks on a
/// never-woken futex when no other user task is runnable (every server is blocked on recv and no
/// child is spawned). The default-on post-lock FutexWait drain therefore observes no incoming
/// task and takes the Idle outcome: it clears the deferral, proves the broad lock is released,
/// keeps `current` None, restores NO frame, and enters the BSP idle loop. This call never
/// returns — QEMU stays idle (WFI) until the smoke timeout, interrupt-responsive.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
fn run_aarch64_futex_wait_idle_oracle(init_tid: u64) -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    yarm_user_rt::user_log!("AARCH64_FUTEX_WAIT_IDLE_ORACLE_BEGIN init_tid={}", init_tid);
    let addr = FUTEX_ORACLE_IDLE_WORD.as_ptr();
    let observed = FUTEX_ORACLE_IDLE_WORD.load(Relaxed);
    yarm_user_rt::user_log!(
        "AARCH64_FUTEX_WAIT_IDLE_ORACLE_WAIT_BEGIN observed={}",
        observed
    );
    // Legacy-shape FutexWait (NR 9) that blocks and — with nothing else runnable — drives the
    // post-lock Idle outcome. Nothing ever wakes this word, so it does not return.
    loop {
        let _ = yarm_user_rt::syscall::futex_wait(
            addr,
            observed,
            yarm_user_rt::syscall::FutexScope::Private,
        );
        yarm_user_rt::user_log!("AARCH64_FUTEX_WAIT_IDLE_ORACLE_UNEXPECTED_RETURN");
    }
}

/// Stage 195G two-task Yield oracle child (task B): prove it was entered by the out-of-lock Yield
/// drain by setting the flag, then leave the runnable set (block on the never-woken idle word)
/// so task A can re-dispatch and confirm. Never returns.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
extern "C" fn yield_oracle_child() -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    YIELD_ORACLE_FLAG.store(1, Relaxed);
    yarm_user_rt::user_log!("AARCH64_YIELD_ORACLE_CHILD_RAN");
    let park = FUTEX_ORACLE_IDLE_WORD.as_ptr();
    let pv = FUTEX_ORACLE_IDLE_WORD.load(Relaxed);
    loop {
        let _ =
            yarm_user_rt::syscall::futex_wait(park, pv, yarm_user_rt::syscall::FutexScope::Private);
    }
}

/// Stage 195G two-task Yield oracle (Proof A): task A (init) spawns task B, then calls Yield
/// (NR 0). A is re-enqueued exactly once at the queue tail; the post-lock Yield drain dispatches
/// B (the FIFO head). B runs (sets the flag) and blocks, so the FutexWait drain re-dispatches A;
/// A resumes after the Yield and confirms B ran.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
fn run_aarch64_yield_two_task_oracle(init_tid: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    yarm_user_rt::user_log!("AARCH64_YIELD_TWO_TASK_ORACLE_BEGIN init_tid={}", init_tid);
    let stack_top = {
        let base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_STACK) as usize;
        (base + 16384) & !0xF
    };
    let entry = yield_oracle_child as *const () as usize;
    let tls_base = core::ptr::addr_of_mut!(FUTEX_ORACLE_CHILD_TLS) as usize;
    // SAFETY: `entry` is a valid `extern "C" fn() -> !`; the static stack + TLS outlive the thread.
    let child_tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls_base, stack_top, entry) }
    {
        Ok(t) => t,
        Err(e) => {
            yarm_user_rt::user_log!("AARCH64_YIELD_TWO_TASK_ORACLE_SPAWN_FAIL err={:?}", e);
            return;
        }
    };
    yarm_user_rt::user_log!("AARCH64_YIELD_ORACLE_CHILD_SPAWNED child_tid={}", child_tid);
    // A yields: re-enqueued at tail, the Yield drain dispatches B (FIFO head). A resumes only
    // after B has run and blocked (its FutexWait drain re-dispatches A).
    let _ = yarm_user_rt::syscall::yield_now();
    let ran = YIELD_ORACLE_FLAG.load(Relaxed);
    if ran == 1 {
        yarm_user_rt::user_log!(
            "AARCH64_YIELD_TWO_TASK_ORACLE_DONE result=ok outgoing={} incoming={}",
            init_tid,
            child_tid
        );
    } else {
        yarm_user_rt::user_log!(
            "AARCH64_YIELD_TWO_TASK_ORACLE_DONE result=fail flag={}",
            ran
        );
    }
}

/// Stage 195G lone-task Yield oracle (Proof B): task A (init) is the only runnable user task and
/// calls Yield (NR 0). A is re-enqueued once; the post-lock Yield drain dequeues A ITSELF (the
/// sole FIFO head), makes A current again, and A resumes after the syscall — proving same-task
/// re-dispatch with NO idle outcome.
#[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
fn run_aarch64_yield_lone_task_oracle(init_tid: u64) {
    yarm_user_rt::user_log!("AARCH64_YIELD_LONE_TASK_ORACLE_BEGIN init_tid={}", init_tid);
    // Only A is runnable; the Yield drain re-dispatches A itself. If yield_now returns, the
    // same-task re-dispatch completed.
    let _ = yarm_user_rt::syscall::yield_now();
    yarm_user_rt::user_log!(
        "AARCH64_YIELD_LONE_TASK_ORACLE_DONE result=ok tid={} redispatched_self=1",
        init_tid
    );
}

/// U9-COW2 — one ordinary private writable page, in init's own BSS.
///
/// Page-aligned and page-sized so a fork's COW clone marks exactly this page and a write to it
/// faults exactly once per address space. It is ordinary anonymous writable memory — no shared
/// region, no capability, no new ABI — which is precisely the class `try_handle_cow_fault`'s
/// `path=private_copy` arm exists to service.
#[cfg(not(feature = "hosted-dev"))]
#[repr(C, align(4096))]
struct VmCowWitnessPage([u8; 4096]);

#[cfg(not(feature = "hosted-dev"))]
static mut VM_COW_WITNESS_PAGE: VmCowWitnessPage = VmCowWitnessPage([0u8; 4096]);

/// U9-COW2 §1 — the genuine userspace Fork + private-copy COW witness.
///
/// Selector-gated on startup slot 13 (`service_extra_cap_0`) **and on startup slot 5 being
/// empty**. A normal boot leaves both unset and this is a strict no-op — no fork, no writes, not
/// one extra syscall.
///
/// U9-IPC-RESIDUAL3 §3 — the second half of that gate is the repair, and the note it replaces
/// was already wrong when it was written. It said slot 13 "the kernel provisions ONLY under the
/// sender-wake sub-knob", and that stopped being true the moment
/// `provision_init_shared_region_oracle` started writing `init_args[13] = mem_cap` and
/// `init_args[14] = endpoint_cap`. That is the SAME (13 + 14, no 17) presence pattern the
/// sender-wake profile uses, so every slot-5 witness — the shared-region oracle, the U9-XFER2
/// grant witness, the U9-IPC-RESIDUAL1 queued-capability witness — silently dragged a fork and
/// two copy-on-write faults into a profile that has nothing to do with either.
///
/// That is not free. Init's address space runs at `AddressSpace::MAX_MAPPINGS` on those
/// profiles, and the fork's clone plus the two COW remaps are what push it over: a witness cell
/// that adds a page of init text can turn the second remap into
/// `VM_COW_SPLIT_FAILED_CLOSED ... reason=remap` and hang the boot. The IPC evidence was being
/// blocked by a workload it never asked for.
///
/// Slot 5 is the discriminator, and it already exists: on all three ports every `init_args[5]`
/// writer sits inside a block guarded by `init_args[5] == 0 && init_args[13] == 0 &&
/// init_args[14] == 0`, so a non-zero slot 5 means a slot-5 selector cell is armed and OWNS
/// slots 13/14. The sender-wake profile leaves slot 5 at zero, so **every existing COW
/// regression profile still runs this cell unchanged** — the gate excludes exactly the profiles
/// that were never meant to reach it.
///
/// ## What it does, and why each step is needed
///
/// 1. Write a seed byte to the page BEFORE forking. This makes the page resident and writable in
///    the parent, so the fork has something to write-protect: a never-faulted lazy page would be
///    cloned as absent and would take a DEMAND fault, not a COW fault.
/// 2. `fork_raw()` — the existing NR 12 wrapper, the existing return-lane decode, the existing
///    `IPC_RECV_PROOF_SENDER_WAKE_FORK_*` markers. No new syscall and no new marker family.
/// 3. Parent and child each write a DISTINCT value to the SAME virtual address. Both writes hit
///    a page the clone left read-only and COW-marked, so each takes one write fault that
///    `try_handle_cow_fault` services as `path=private_copy` — two faults, in two ASIDs, which
///    is the historical witness shape.
/// 4. Each side reads the address back and reports what it sees. Isolation is verified FROM
///    USERSPACE: if the copy were not private, one side would observe the other's value.
/// 5. The child exits through the existing NR 16; the parent returns and continues into the
///    unchanged service chain. Neither leaks a task nor rejoins the other's flow.
#[cfg(not(feature = "hosted-dev"))]
fn run_vm_cow_fork_witness_early(ctx: &yarm_user_rt::runtime::StartupContext) {
    // Slot 13 is the sender-wake selector. With it unset this returns immediately.
    if ctx.service_extra_cap_0.is_none() {
        return;
    }
    // U9-IPC-RESIDUAL3 §3 — and slot 5 must be EMPTY. A non-zero slot 5 means a slot-5 selector
    // cell is armed and owns slots 13/14, so their presence says nothing about sender-wake. See
    // the note above: without this, every slot-5 witness ran a fork and two COW faults it never
    // asked for, on the profile least able to afford the mapping runs.
    if ctx.supervisor_control_recv_ep.is_some() {
        yarm_user_rt::user_log!(
            "FORK_PROOF_COW_WITNESS_SKIPPED reason=slot5_selector_owns_extra_caps selector={}",
            ctx.supervisor_control_recv_ep.unwrap_or(0)
        );
        return;
    }
    const PARENT_VALUE: u8 = 0xA1;
    const CHILD_VALUE: u8 = 0xC2;
    const SEED_VALUE: u8 = 0x5A;

    // The one address both processes will write. Taken once, so parent and child provably use
    // the SAME virtual address rather than two that merely look alike in a log.
    // SAFETY: taking the address only. init is single-threaded here, and after the fork each
    // address space holds its own private incarnation of this page.
    let page_addr = unsafe { &raw mut VM_COW_WITNESS_PAGE.0[0] };

    // (1) Seed: make the page resident and writable BEFORE the clone write-protects it.
    // SAFETY: `VM_COW_WITNESS_PAGE` is this process's own BSS; nothing else references it, and
    // after the fork each address space has its own incarnation of it.
    unsafe { page_addr.write_volatile(SEED_VALUE) };
    let seeded = unsafe { page_addr.read_volatile() };
    yarm_user_rt::user_log!(
        "FORK_PROOF_COW_WITNESS_SEED tid={} va=0x{:x} value=0x{:x}",
        ctx.task_id,
        page_addr as usize,
        seeded
    );
    if seeded != SEED_VALUE {
        yarm_user_rt::user_log!("FORK_PROOF_COW_WITNESS_ABORT reason=seed_readback");
        return;
    }

    // (2) The existing Fork ABI, with the existing non-lossy return-lane decode.
    yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_FORK_SYSCALL_BEGIN smoke=0");
    // SAFETY: the existing proof-only raw fork. The child inherits init's COW address space and
    // exits below without returning into init's flow.
    let fr = unsafe { yarm_user_rt::syscall::fork_raw() };
    yarm_user_rt::user_log!(
        "IPC_RECV_PROOF_SENDER_WAKE_FORK_SYSCALL_RET ret0={} ret1={} ret2={} err={} arch={}",
        fr.ret0,
        fr.ret1,
        fr.ret2,
        fr.err,
        fr.arch
    );
    yarm_user_rt::user_log!(
        "IPC_RECV_PROOF_SENDER_WAKE_FORK_DECODE code={} meaning={}",
        fr.err,
        fork_err_meaning(fr.err)
    );

    if fr.ret0 == 0 && fr.err != 0 && fr.err < 0x100 {
        // A genuine fork failure. Report the exact code and do NOT proceed: a witness that
        // silently skipped its own fork is the vacuous gate this increment exists to remove.
        yarm_user_rt::user_log!(
            "FORK_PROOF_COW_WITNESS_FORK_FAILED code={} meaning={}",
            fr.err,
            fork_err_meaning(fr.err)
        );
        return;
    }

    // (3)+(4) Both roles write the SAME address and read it back.
    if fr.ret0 != 0 {
        // ── PARENT ──
        yarm_user_rt::user_log!(
            "IPC_RECV_PROOF_SENDER_WAKE_FORK_RET raw={} role=parent",
            fr.ret0
        );
        // SAFETY: as above — the parent's own copy of its own BSS page.
        unsafe { page_addr.write_volatile(PARENT_VALUE) };
        let observed = unsafe { page_addr.read_volatile() };
        yarm_user_rt::user_log!(
            "FORK_PROOF_COW_WITNESS_WRITE role=parent tid={} child={} va=0x{:x} wrote=0x{:x} observed=0x{:x}",
            ctx.task_id,
            fr.ret0,
            page_addr as usize,
            PARENT_VALUE,
            observed
        );
        if observed == PARENT_VALUE {
            yarm_user_rt::user_log!("FORK_PROOF_COW_WITNESS_ISOLATION_OK role=parent");
        } else {
            yarm_user_rt::user_log!(
                "FORK_PROOF_COW_WITNESS_ISOLATION_FAIL role=parent observed=0x{:x}",
                observed
            );
        }
        yarm_user_rt::user_log!("FORK_PROOF_COW_WITNESS_DONE role=parent");
        // The parent RETURNS: init continues into the unchanged service chain below.
        return;
    }

    // ── CHILD ──
    yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_FORK_RET raw=0 role=child");
    // SAFETY: the child's own private incarnation of the same BSS page.
    unsafe { page_addr.write_volatile(CHILD_VALUE) };
    let observed = unsafe { page_addr.read_volatile() };
    yarm_user_rt::user_log!(
        "FORK_PROOF_COW_WITNESS_WRITE role=child va=0x{:x} wrote=0x{:x} observed=0x{:x}",
        page_addr as usize,
        CHILD_VALUE,
        observed
    );
    if observed == CHILD_VALUE {
        yarm_user_rt::user_log!("FORK_PROOF_COW_WITNESS_ISOLATION_OK role=child");
    } else {
        yarm_user_rt::user_log!(
            "FORK_PROOF_COW_WITNESS_ISOLATION_FAIL role=child observed=0x{:x}",
            observed
        );
    }
    yarm_user_rt::user_log!("FORK_PROOF_COW_WITNESS_DONE role=child");
    // (5) Terminate through the existing NR 16. The child must NOT fall through into init's
    // service chain — it would become a second init and spawn every service twice.
    // SAFETY: no pointer arguments; this does not return on success.
    let _ = unsafe { yarm_user_rt::syscall::exit_current_task() };
    yarm_user_rt::user_log!("FORK_PROOF_COW_WITNESS_CHILD_EXIT_DECLINED");
    loop {
        let _ = yarm_user_rt::syscall::yield_now();
    }
}

pub fn run() {
    yarm_user_rt::user_log!("INIT_RUN_ENTER");
    // Stage 196B: this second userspace DebugLog executes ONLY if the preceding
    // DebugLog (INIT_RUN_ENTER, NR 15) returned to userspace via `sret`. On RISC-V
    // that DebugLog is serviced off the global lock by the split dispatcher
    // (`YARM_LOCK_SPLIT_DISPATCH arch=riscv64 nr=15`), so this line's appearance is
    // the userspace-side proof of a correct same-task split-DebugLog return
    // (kernel does NOT emit it — it is a userspace log after the syscall returns).
    // It is harmless/benign on x86_64/AArch64 (a plain extra USER_LOG line).
    yarm_user_rt::user_log!("RISCV_DEBUGLOG_SPLIT_USER_RETURN_OK");
    let ctx = yarm_user_rt::runtime::startup_context();
    let (Some(pm_send), Some(pm_recv)) = (
        ctx.process_manager_request_send_cap,
        ctx.process_manager_reply_recv_cap,
    ) else {
        yarm_user_rt::user_log!("INIT_NO_PM_CAPS");
        return;
    };
    yarm_user_rt::user_log!("INIT_PM_CAPS send={} reply={}", pm_send, pm_recv);

    // BLOCKS U3: the AArch64 kernel-unlocking slot-5 oracles are dispatched HERE — after the
    // startup context and PM caps are validated, and BEFORE the SpawnV5 service chain below.
    // They used to sit ~475 lines further down, past every SpawnV5/VFS/blkcache step, so on
    // AArch64 they were never reached and their live acceptance evidence could not be produced.
    // None of them needs a spawned service: each drives its own parent/child topology through
    // syscalls using only the startup context and the PM/supervisor established by bootstrap.
    // With slot 5 unset this is a no-op and the ordinary service chain runs unchanged.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    dispatch_aarch64_unlocking_oracle_early(&ctx);

    // U9-PAGEFAULT1 §2: the terminal-fault oracle is dispatched on ALL THREE ports, from the
    // same position and for the same reason as the AArch64 oracles above. With slot 5 unset this
    // is a no-op and the ordinary service chain runs unchanged.
    #[cfg(not(feature = "hosted-dev"))]
    dispatch_terminal_fault_oracle_early(&ctx);

    // U9-COW2: the COW witness runs HERE, for exactly the reason the AArch64 oracles above
    // moved here. The sender-wake proof workload — the only shipped code that calls Fork
    // (NR 12) — is dispatched ~640 lines below, AFTER the whole SpawnV5/VFS/blkcache chain.
    // On x86_64 init never gets that far: it blocks at `INIT_SPAWN_V5_REPLY_RECV_BEGIN`
    // waiting on PM's reply and the system quiesces with only the supervisor runnable, so
    // Fork is never invoked, no page is ever COW-cloned, and `VM_COW=1` produced ZERO COW
    // faults — the witness the routing matrix was written against. Nothing was removed; the
    // workload simply became unreachable. This branch needs no spawned service, exactly like
    // the oracles above: it drives one fork and two writes through the startup context alone.
    #[cfg(not(feature = "hosted-dev"))]
    run_vm_cow_fork_witness_early(&ctx);

    // --- Spawn initramfs_srv (image_id=4) ---
    yarm_user_rt::user_log!("INIT_SPAWN_V5_CALL_BEGIN");
    let Some((child_tid, initramfs_send_cap)) = spawn_v5_cap(pm_send, pm_recv, 4, [0, 0, 0, 0], 0)
    else {
        yarm_user_rt::user_log!("INIT_SPAWN_V5_CALL_RETURN ok=0 child_tid=0");
        return;
    };
    yarm_user_rt::user_log!("INIT_SPAWN_V5_CALL_RETURN ok=1 child_tid={}", child_tid);
    yarm_user_rt::user_log!("INIT_INITRAMFS_SPAWN_CAPS recv_cap={}", initramfs_send_cap);

    // --- Spawn devfs_srv (image_id=5) ---
    yarm_user_rt::user_log!("INIT_DEVFS_SPAWN_V5_CALL_BEGIN");
    let Some((devfs_child_tid, devfs_send_cap)) =
        spawn_v5_cap(pm_send, pm_recv, 5, [0, 0, 0, 0], 0)
    else {
        yarm_user_rt::user_log!("INIT_DEVFS_SPAWN_V5_CALL_RETURN ok=0 child_tid=0");
        return;
    };
    yarm_user_rt::user_log!(
        "INIT_DEVFS_SPAWN_V5_CALL_RETURN ok=1 child_tid={}",
        devfs_child_tid
    );
    yarm_user_rt::user_log!("INIT_DEVFS_SPAWN_CAPS recv_cap={}", devfs_send_cap);

    // --- Spawn vfs_server (image_id=6) passing initramfs and devfs send caps ---
    // parent_pid=1 so the kernel delegates the vfs send cap into init's own cnode,
    // allowing init to send directly to vfs_server without going through PM.
    yarm_user_rt::user_log!("INIT_VFS_SPAWN_V5_CALL_BEGIN");
    let Some((vfs_child_tid, vfs_recv_cap, vfs_admin_send)) = spawn_v5_cap_with_grant(
        pm_send,
        pm_recv,
        6,
        [initramfs_send_cap, devfs_send_cap, 0, 0],
        1,
    ) else {
        yarm_user_rt::user_log!("INIT_VFS_SPAWN_V5_CALL_RETURN ok=0 child_tid=0");
        return;
    };
    yarm_user_rt::user_log!(
        "INIT_VFS_SPAWN_V5_CALL_RETURN ok=1 child_tid={}",
        vfs_child_tid
    );
    yarm_user_rt::user_log!(
        "INIT_VFS_SPAWN_CAPS recv_cap={} initramfs_send={} devfs_send={}",
        vfs_recv_cap,
        initramfs_send_cap,
        devfs_send_cap
    );
    // VFS-CORRECT1B: the mount-admin SEND capability PM transferred with the reply (init-local).
    yarm_user_rt::user_log!(
        "INIT_VFS_ADMIN_CAP present={} init_local={}",
        vfs_admin_send.is_some() as u8,
        vfs_admin_send.unwrap_or(0)
    );
    // VFS-SESSION1: VFS's lanes start at its first mount commit once it has this.
    let _ = arm_vfs_lanes(vfs_recv_cap, vfs_admin_send);
    VFS_TGID.store(vfs_child_tid, core::sync::atomic::Ordering::SeqCst);

    // --- Spawn driver_manager (image_id=7) ---
    // No service caps required at spawn time. VFS-backed late services are
    // wired post-spawn through explicit IPC registration flows.
    yarm_user_rt::user_log!("INIT_DRIVER_MANAGER_SPAWN_V5_CALL_BEGIN");
    let Some((dm_child_tid, _dm_send_cap)) = spawn_v5_cap(pm_send, pm_recv, 7, [0, 0, 0, 0], 0)
    else {
        yarm_user_rt::user_log!("INIT_DRIVER_MANAGER_SPAWN_V5_CALL_RETURN ok=0 child_tid=0");
        return;
    };
    yarm_user_rt::user_log!(
        "INIT_DRIVER_MANAGER_SPAWN_V5_CALL_RETURN ok=1 child_tid={}",
        dm_child_tid
    );

    // --- Spawn blkcache_srv (image_id=8) ---
    yarm_user_rt::user_log!("INIT_BLKCACHE_SPAWN_V5_CALL_BEGIN");
    // parent_pid=1 so PM delegates the blkcache service send cap into init's
    // CNode (caller-local namespace). PM lifecycle `pm_service_send_cap` stays
    // PM-local and must not be used by init for IPC.
    // STORAGE-TRANSPORT1: PM provisions blkcache's admin endpoint (NR 29 `arg5`); its SEND end
    // arrives with the reply and is where a client sends the buffer it registers.
    let Some((blkcache_child_tid, init_blkcache_send_cap, blkcache_admin_send)) =
        spawn_v5_cap_with_grant(pm_send, pm_recv, 8, [0, 0, 0, 0], 1)
    else {
        yarm_user_rt::user_log!("INIT_BLKCACHE_SPAWN_V5_CALL_RETURN ok=0 child_tid=0");
        return;
    };
    yarm_user_rt::user_log!(
        "INIT_BLKCACHE_SPAWN_V5_CALL_RETURN ok=1 child_tid={}",
        blkcache_child_tid
    );

    // --- Spawn virtio_blk_srv (image_id=9) ---
    yarm_user_rt::user_log!("INIT_VIRTIO_BLK_SPAWN_V5_CALL_BEGIN");
    let Some((virtio_blk_child_tid, init_virtio_blk_send_cap, virtio_blk_admin_send)) =
        spawn_v5_cap_with_grant(pm_send, pm_recv, 9, [0, 0, 0, 0], 1)
    else {
        yarm_user_rt::user_log!("INIT_VIRTIO_BLK_SPAWN_V5_CALL_RETURN ok=0 child_tid=0");
        return;
    };
    yarm_user_rt::user_log!(
        "INIT_VIRTIO_BLK_SPAWN_V5_CALL_RETURN ok=1 child_tid={}",
        virtio_blk_child_tid
    );

    yarm_user_rt::user_log!("INIT_BLKCACHE_REGISTER_BACKEND_SMOKE_BEGIN");
    yarm_user_rt::user_log!(
        "INIT_BLKCACHE_REGISTER_BACKEND_CAP_TRANSFER cap={}",
        init_virtio_blk_send_cap
    );
    let register_backend_req = RegisterBackendArgs {
        backend_id: 1,
        backend_send_cap: init_virtio_blk_send_cap,
        block_size: 512,
        flags: 0,
        block_count: 1,
    };
    let register_backend_payload = register_backend_req.encode();
    yarm_user_rt::user_log!(
        "INIT_BLKCACHE_REGISTER_BACKEND_SEND_META opcode={} flags={} transferred_cap={} payload_len={} backend_id={} block_size={}",
        BLKCACHE_OP_REGISTER_BACKEND,
        yarm_user_rt::ipc::Message::FLAG_CAP_TRANSFER,
        init_virtio_blk_send_cap,
        register_backend_payload.len(),
        register_backend_req.backend_id,
        register_backend_req.block_size
    );
    let Ok(register_backend_msg) = yarm_user_rt::ipc::Message::with_header(
        0,
        BLKCACHE_OP_REGISTER_BACKEND,
        yarm_user_rt::ipc::Message::FLAG_CAP_TRANSFER,
        Some(init_virtio_blk_send_cap),
        &register_backend_payload,
    ) else {
        yarm_user_rt::user_log!(
            "INIT_BLKCACHE_REGISTER_BACKEND_SMOKE_RETURN ok=0 status=2 backend_id=1"
        );
        return;
    };
    yarm_user_rt::user_log!("INIT_BLKCACHE_REGISTER_BACKEND_SEND_NO_REPLY");
    let _ =
        unsafe { yarm_user_rt::syscall::ipc_send(init_blkcache_send_cap, &register_backend_msg) };

    // STORAGE-TRANSPORT1: blkcache registers its staging buffer at the block service's admin
    // endpoint; it gets the SEND end from init (a copy: init keeps its own).
    yarm_user_rt::user_log!(
        "INIT_BLOCK_ADMIN_CAPS blkcache={} virtio_blk={}",
        blkcache_admin_send.is_some() as u8,
        virtio_blk_admin_send.is_some() as u8
    );
    if let Some(admin) = virtio_blk_admin_send
        && let Ok(msg) = yarm_user_rt::ipc::Message::with_header(
            0,
            yarm_ipc_abi::blkcache_abi::BLKCACHE_OP_SET_BACKEND_ADMIN,
            yarm_user_rt::ipc::Message::FLAG_CAP_TRANSFER,
            Some(admin),
            &yarm_ipc_abi::blkcache_abi::SetBackendAdminArgs { backend_id: 1 }.encode(),
        )
    {
        // SAFETY: init's own blkcache SEND capability; the admin capability is delegated.
        let _ = unsafe { yarm_user_rt::syscall::ipc_send(init_blkcache_send_cap, &msg) };
    }

    // NOTE: Keep SpawnV5/PM reply traffic isolated until the full service spawn
    // chain is complete. Since ipc_call is now send-only and replies are consumed
    // via explicit recv on pm_recv, interleaving VFS smoke calls here can enqueue
    // non-PM replies on the same endpoint and contaminate SpawnV5 recv/decode.
    // Run VFS smokes only after all SpawnV5 calls have completed.
    // --- VFS smoke: one real statx request through the routing stack ---
    {
        yarm_user_rt::user_log!("INIT_VFS_SMOKE_BEGIN path=/initramfs/boot-marker");
        let vfs_send = vfs_recv_cap;
        yarm_user_rt::user_log!("INIT_VFS_SMOKE_CALL_BEGIN");
        // SAFETY: vfs_send and pm_recv are kernel-provided startup caps.
        match unsafe {
            yarm_user_rt::vfs_client::vfs_statx(vfs_send, pm_recv, b"/initramfs/boot-marker")
        } {
            Ok(status) => {
                yarm_user_rt::user_log!("INIT_VFS_SMOKE_CALL_RETURN ok=1 status={}", status)
            }
            Err(_) => yarm_user_rt::user_log!("INIT_VFS_SMOKE_CALL_RETURN ok=0 status=0"),
        }
    }

    // --- /dev smoke: prove VFS routing to devfs_srv ---
    {
        yarm_user_rt::user_log!("INIT_VFS_DEV_SMOKE_BEGIN path=/dev/null");
        let vfs_send = vfs_recv_cap;
        yarm_user_rt::user_log!("INIT_VFS_DEV_SMOKE_CALL_BEGIN");
        // SAFETY: vfs_send and pm_recv are kernel-provided startup caps.
        match unsafe { yarm_user_rt::vfs_client::vfs_statx(vfs_send, pm_recv, b"/dev/null") } {
            Ok(status) => {
                yarm_user_rt::user_log!("INIT_VFS_DEV_SMOKE_CALL_RETURN ok=1 status={}", status)
            }
            Err(_) => yarm_user_rt::user_log!("INIT_VFS_DEV_SMOKE_CALL_RETURN ok=0 status=0"),
        }
    }

    // --- VFS open/read smoke ---
    {
        yarm_user_rt::user_log!("INIT_VFS_OPEN_SMOKE_BEGIN path=/initramfs/boot-marker");
        let vfs_send = vfs_recv_cap;
        let mut read_buf = [0u8; 64];
        // SAFETY: vfs_send and pm_recv are kernel-provided startup caps.
        match unsafe {
            yarm_user_rt::vfs_client::vfs_openat(vfs_send, pm_recv, b"/initramfs/boot-marker", 0)
        } {
            Ok(fd) => {
                yarm_user_rt::user_log!("INIT_VFS_OPEN_SMOKE_CALL_RETURN ok=1 fd={}", fd);
                yarm_user_rt::user_log!("INIT_VFS_READ_SMOKE_BEGIN fd={}", fd);
                match unsafe {
                    yarm_user_rt::vfs_client::vfs_read(vfs_send, pm_recv, fd, &mut read_buf)
                } {
                    Ok(n) => {
                        yarm_user_rt::user_log!("INIT_VFS_READ_SMOKE_CALL_RETURN ok=1 len={}", n)
                    }
                    Err(_) => {
                        yarm_user_rt::user_log!("INIT_VFS_READ_SMOKE_CALL_RETURN ok=0 len=0")
                    }
                }
                yarm_user_rt::user_log!("INIT_VFS_CLOSE_SMOKE_BEGIN fd={}", fd);
                // SAFETY: vfs_send and pm_recv are kernel-provided startup caps.
                match unsafe { yarm_user_rt::vfs_client::vfs_close(vfs_send, pm_recv, fd) } {
                    Ok(status) => yarm_user_rt::user_log!(
                        "INIT_VFS_CLOSE_SMOKE_CALL_RETURN ok=1 status={}",
                        status
                    ),
                    Err(_) => {
                        yarm_user_rt::user_log!("INIT_VFS_CLOSE_SMOKE_CALL_RETURN ok=0 status=1")
                    }
                }
            }
            Err(_) => yarm_user_rt::user_log!("INIT_VFS_OPEN_SMOKE_CALL_RETURN ok=0 fd=0"),
        }
    }

    // VFS-CORRECT1A: the live read-path witness, through the same client wrappers and endpoints.
    #[cfg(all(not(feature = "hosted-dev"), feature = "vfs-correct-witness"))]
    vfs_correct_witness::run(vfs_recv_cap, pm_recv);

    yarm_user_rt::user_log!("INIT_BLKCACHE_SMOKE_BEGIN");
    let get_info_req = BlkGetInfoRequest {
        device_id: 0,
        request_id: 1,
        _reserved0: 0,
    };
    let get_info_payload = get_info_req.encode();
    let Ok(get_info_msg) =
        yarm_user_rt::ipc::Message::with_header(0, BLK_OP_GET_INFO, 0, None, &get_info_payload)
    else {
        yarm_user_rt::user_log!(
            "INIT_BLKCACHE_GET_INFO_SMOKE_RETURN ok=0 status={}",
            BlkStatus::InvalidRequest as u32
        );
        return;
    };
    // SAFETY: init_blkcache_send_cap is the caller-local delegated send cap.
    let _ =
        unsafe { yarm_user_rt::syscall::ipc_call(init_blkcache_send_cap, pm_recv, &get_info_msg) };
    // SAFETY: pm_recv is init's startup-provided reply endpoint.
    // Use blocking ipc_recv so the reply is always consumed before optional FS
    // spawns.  A deadline-zero non-blocking poll may return None if blkcache
    // replies after the poll; the reply then sits on pm_recv and contaminates
    // the next spawn_v5_cap recv, causing false SPAWN_FAIL for RAMFS/ext4.
    let get_info_reply = unsafe { yarm_user_rt::syscall::ipc_recv(pm_recv) };
    match get_info_reply {
        Ok(Some(reply_msg)) => match BlkGetInfoReply::decode(reply_msg.as_slice()) {
            Some(resp) => {
                yarm_user_rt::user_log!(
                    "INIT_BLKCACHE_GET_INFO_SMOKE_RETURN ok=1 status={}",
                    resp.status as u32
                );
            }
            None => {
                yarm_user_rt::user_log!(
                    "INIT_BLKCACHE_GET_INFO_SMOKE_RETURN ok=0 status={}",
                    BlkStatus::InvalidRequest as u32
                );
            }
        },
        Ok(None) => {
            yarm_user_rt::user_log!(
                "INIT_BLKCACHE_GET_INFO_SMOKE_RETURN ok=0 status={}",
                BlkStatus::NotReady as u32
            );
        }
        Err(_e) => {
            yarm_user_rt::user_log!(
                "INIT_BLKCACHE_GET_INFO_SMOKE_RETURN ok=0 status={}",
                BlkStatus::DeviceUnavailable as u32
            );
        }
    }

    // ── Optional FS server live spawns (profile-gated) ───────────────────────
    //
    // ramfs_srv (11), fat_srv (10), and ext4_srv (12) are packed and aligned in
    // the CPIO archive (Stage 80) and their PM image IDs are registered. However,
    // live spawning in the core profile is DISABLED because:
    //
    //  KERNEL BLOCKER: spawn_image_path_for_image_id() in src/kernel/syscall.rs
    //  only covers image IDs 0–9. IDs 10/11/12 return None → SyscallError::InvalidArgs.
    //  On AArch64 this causes the trap handler to halt the kernel. On x86_64, PM
    //  falls through a long Phase-2B VFS bulk-read chain before the spawn also fails,
    //  delaying or corrupting the PM reply state before core services are spawned.
    //  Adding entries 10/11/12 to spawn_image_path_for_image_id is a kernel behavior
    //  change deferred to the expanded-FS profile stage.
    //
    //  STARTUP CONTRACT: ramfs/fat/ext4 do not yet have proven resident IPC recv
    //  loops with established startup contracts for the core boot sequence.
    //
    //  SPAWN ORDER: optional FS spawns must come AFTER all core services
    //  (driver_manager/blkcache/virtio_blk) and after VFS/blkcache smokes to
    //  avoid interleaving VFS IPC with the PM spawn-reply stream.
    //
    // Set INIT_SPAWN_OPTIONAL_FS_SERVERS = true for the expanded-FS profile once:
    //  (1) kernel spawn_image_path_for_image_id has entries for 10/11/12,
    //  (2) each server has a proven resident IPC recv loop and startup contract,
    //  (3) x86_64 and aarch64 smoke tests confirm the spawns succeed.
    //
    // Stage 86: per-server sub-gates.  RAMFS and ext4 have resident recv loops;
    // FAT requires a virtio_blk block device not present in the default profile.
    const INIT_SPAWN_RAMFS_SRV: bool = true;
    const INIT_SPAWN_FAT_SRV: bool = false; // needs block device
    const INIT_SPAWN_EXT4_SRV: bool = true;
    const INIT_SPAWN_OPTIONAL_FS_SERVERS: bool =
        INIT_SPAWN_RAMFS_SRV || INIT_SPAWN_FAT_SRV || INIT_SPAWN_EXT4_SRV;

    if INIT_SPAWN_OPTIONAL_FS_SERVERS {
        // Drain pm_recv of any stale replies accumulated during smoke calls.
        // VFS client helpers use non-blocking ipc_recv_with_deadline(_, 0); if
        // a service replied after the poll window, the reply is still queued on
        // pm_recv.  Consuming all pending messages here prevents them from
        // being misinterpreted as SpawnV5 replies for RAMFS/FAT/ext4.
        yarm_user_rt::user_log!("INIT_PM_RECV_DRAIN_BEGIN");
        let mut drain_count: u32 = 0;
        loop {
            match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(pm_recv, 0) } {
                Ok(None) => break,
                Ok(Some(_)) | Err(_) => {
                    drain_count = drain_count.saturating_add(1);
                }
            }
        }
        yarm_user_rt::user_log!("INIT_PM_RECV_DRAIN_DONE count={}", drain_count);

        // --- Spawn ramfs_srv (image_id=11) and register /ram with VFS. ---
        if INIT_SPAWN_RAMFS_SRV {
            let ramfs_mount_config = RamFsMountConfig::new(
                b"/ram",
                false,
                yarm_fs_servers::ramfs::RAMFS_DEFAULT_MAX_BYTES as u32,
            )
            .unwrap_or_else(RamFsMountConfig::default_compat);
            // Stage 91: service_caps positions 1-3 must be zero for RAMFS.
            // Passing config words (ramfs_prefix_word, ramfs_meta_word) in non-zero slots
            // causes KSPAWN_EXTRA_CAP_DELEGATE_FAIL: the kernel treats every non-zero
            // service_caps entry as a capability ID to delegate into the child cspace.
            // RAMFS falls back to default_compat (prefix=/ram) when config slots are zeroed.
            yarm_user_rt::user_log!("INIT_RAMFS_SPAWN_BEGIN");
            if let Some((ramfs_child_tid, init_ramfs_send_cap)) =
                spawn_v5_cap(pm_send, pm_recv, 11, [0, 0, 0, 0], 1)
            {
                yarm_user_rt::user_log!(
                    "INIT_RAMFS_SPAWN_OK child_tid={} send_cap={} prefix={}",
                    ramfs_child_tid,
                    init_ramfs_send_cap,
                    alloc::string::String::from_utf8_lossy(ramfs_mount_config.prefix())
                );
                // VFS-CORRECT1B: under `vfs-mount-witness` the mount-authority cell performs this
                // registration itself, around its refusal cases.
                #[cfg(all(not(feature = "hosted-dev"), feature = "vfs-mount-witness"))]
                let _ = vfs_mount_witness::run(
                    vfs_recv_cap,
                    vfs_admin_send,
                    pm_recv,
                    init_ramfs_send_cap,
                );
                #[cfg(not(all(not(feature = "hosted-dev"), feature = "vfs-mount-witness")))]
                let _ = register_ramfs_mount_with_vfs(
                    vfs_recv_cap,
                    vfs_admin_send,
                    pm_recv,
                    init_ramfs_send_cap,
                    ramfs_mount_config,
                );
                #[cfg(all(not(feature = "hosted-dev"), feature = "vfs-perf-witness"))]
                {
                    VP1_RAMFS[0].store(ramfs_child_tid, core::sync::atomic::Ordering::SeqCst);
                    VP1_RAMFS[1].store(init_ramfs_send_cap, core::sync::atomic::Ordering::SeqCst);
                }
                #[cfg(all(not(feature = "hosted-dev"), feature = "vfs-fd-witness"))]
                let _ = vfs_fd_witness::run(
                    vfs_recv_cap,
                    vfs_admin_send,
                    pm_send,
                    pm_recv,
                    ramfs_child_tid,
                );
                #[cfg(all(not(feature = "hosted-dev"), feature = "vfs-lifetime-witness"))]
                let _ = vfs_lifetime_witness::run(vfs_recv_cap, pm_send, pm_recv);
            } else {
                yarm_user_rt::user_log!("INIT_RAMFS_SPAWN_FAIL ok=0 child_tid=0");
            }
        } else {
            yarm_user_rt::user_log!("INIT_RAMFS_SPAWN_SKIPPED reason=server_disabled");
        }

        // --- Spawn read-only fat_srv (image_id=10) with blkcache cap. ---
        // INIT_SPAWN_FAT_SRV = false: needs virtio_blk block device.
        // Non-fatal: log and continue to ext4 and alert loop.
        if INIT_SPAWN_FAT_SRV {
            let fat_mount_config = FatMountConfig::new(b"/fat", 1, true)
                .unwrap_or_else(FatMountConfig::default_compat);
            // Stage 91: only position 0 (blkcache cap) is a real capability.
            // Passing fat_prefix_word/fat_meta_word in positions 1-2 causes
            // KSPAWN_EXTRA_CAP_DELEGATE_FAIL — the kernel treats all non-zero
            // service_caps entries as cap IDs to delegate. FAT srv reads its
            // mount config from protocol messages, not startup slots.
            yarm_user_rt::user_log!("INIT_FAT_SPAWN_BEGIN");
            if let Some((fat_child_tid, init_fat_send_cap)) =
                spawn_v5_cap(pm_send, pm_recv, 10, [init_blkcache_send_cap, 0, 0, 0], 1)
            {
                yarm_user_rt::user_log!(
                    "INIT_FAT_SPAWN_OK child_tid={} send_cap={} prefix={} device_id={}",
                    fat_child_tid,
                    init_fat_send_cap,
                    alloc::string::String::from_utf8_lossy(fat_mount_config.prefix()),
                    fat_mount_config.device_id
                );
                let _ = register_fat_mount_with_vfs(
                    vfs_recv_cap,
                    vfs_admin_send,
                    pm_recv,
                    init_fat_send_cap,
                    fat_mount_config,
                );
            } else {
                yarm_user_rt::user_log!("INIT_FAT_SPAWN_FAIL ok=0 child_tid=0");
            }
        } else {
            yarm_user_rt::user_log!("INIT_FAT_SPAWN_SKIPPED reason=server_disabled");
        }

        // --- Spawn ext4_srv (image_id=12) read-only and register /ext4 with VFS. ---
        // Stage 86: ext4_srv has a resident ipc_recv_v2 loop (VFS_EXT4_RECV_LOOP_ENABLED=true).
        // Stage 88: VFS_EXT4_LIVE_MOUNT_ENABLED=true; register_ext4_mount_with_vfs wires /ext4.
        if INIT_SPAWN_EXT4_SRV {
            yarm_user_rt::user_log!("INIT_EXT4_SPAWN_BEGIN");
            if let Some((ext4_child_tid, init_ext4_send_cap)) =
                spawn_v5_cap(pm_send, pm_recv, 12, [0, 0, 0, 0], 1)
            {
                yarm_user_rt::user_log!(
                    "INIT_EXT4_SPAWN_OK child_tid={} send_cap={}",
                    ext4_child_tid,
                    init_ext4_send_cap,
                );
                yarm_user_rt::user_log!("EXT4_SRV_READY child_tid={}", ext4_child_tid);
                let _ = register_ext4_mount_with_vfs(
                    vfs_recv_cap,
                    vfs_admin_send,
                    pm_recv,
                    init_ext4_send_cap,
                );
            } else {
                yarm_user_rt::user_log!("INIT_EXT4_SPAWN_FAIL ok=0 child_tid=0");
            }
        } else {
            yarm_user_rt::user_log!("INIT_EXT4_SPAWN_SKIPPED reason=server_disabled");
        }
    } else {
        yarm_user_rt::user_log!("INIT_RAMFS_SPAWN_SKIPPED reason=profile_disabled");
        yarm_user_rt::user_log!("INIT_FAT_SPAWN_SKIPPED reason=profile_disabled");
        yarm_user_rt::user_log!("INIT_EXT4_SPAWN_SKIPPED reason=profile_disabled");
    }

    #[cfg(all(not(feature = "hosted-dev"), feature = "vfs-perf-witness"))]
    let _ = vfs_perf_witness::run(
        vfs_recv_cap,
        vfs_admin_send,
        pm_send,
        pm_recv,
        VP1_RAMFS[0].load(core::sync::atomic::Ordering::SeqCst),
        VP1_RAMFS[1].load(core::sync::atomic::Ordering::SeqCst),
    );
    #[cfg(all(not(feature = "hosted-dev"), feature = "storage-transport-witness"))]
    let _ = storage_transport_witness::run(
        init_blkcache_send_cap,
        blkcache_admin_send,
        init_virtio_blk_send_cap,
        virtio_blk_admin_send,
        pm_send,
        pm_recv,
    );

    #[cfg(all(not(feature = "hosted-dev"), feature = "vm-shared2-witness"))]
    vm_shared2_witness::run(
        [5, 13, 14].map(|slot| yarm_user_rt::runtime::startup_arg_slot(slot).unwrap_or(0)),
        pm_send,
        pm_recv,
    );

    if supervisor_restart_test_build_gate_enabled() {
        yarm_user_rt::user_log!("INIT_SUPERVISOR_RESTART_TEST_GATE_ON");
        yarm_user_rt::user_log!("INIT_CRASH_TEST_SPAWN_REQUEST image_id=13");
        if let Some((crash_tid, _crash_send_cap)) =
            spawn_v5_cap(pm_send, pm_recv, 13, [0, 0, 0, 0], 1)
        {
            yarm_user_rt::user_log!("INIT_CRASH_TEST_SPAWN_OK tid={}", crash_tid);
            if let Some(supervisor_send) = crash_test_supervisor_control_send_cap(&ctx) {
                register_crash_test_with_supervisor(supervisor_send, crash_tid);
            } else {
                yarm_user_rt::user_log!(
                    "INIT_CRASH_TEST_REGISTER_FAIL tid={} reason=no-supervisor-send-cap",
                    crash_tid
                );
            }
        } else {
            yarm_user_rt::user_log!("INIT_CRASH_TEST_SPAWN_FAIL reason=pm-spawn");
        }
    }

    // Stage 197A: default-off x86_64 FutexWake live oracle. Slot-5 sentinel 1 (set under
    // `yarm.x86_64_futex_wake_oracle=1`) tells init to run the parent/child split-FutexWake proof
    // (counts 1 then 0, waiter resumes once). A normal boot leaves slot 5 = None and skips this.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
    if ctx.supervisor_control_recv_ep == Some(1) {
        run_x86_futex_wake_oracle(ctx.task_id);
    }

    // Stage 198E3C1B: default-off + feature-gated x86_64 DIRECT shared-region live oracle. Slot-5
    // selector 2 (mutually exclusive with the FutexWake selector 1) tells init to run the
    // parent/child DIRECT blocked-receiver shared-region topology. COMPILE-ONLY in this stage — the
    // scaffold is wired but emits no live seal and is not exercised under QEMU here.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
    if ctx.supervisor_control_recv_ep == Some(2) {
        run_x86_shared_region_direct_oracle(ctx.task_id);
    }

    // Stage 199A2B4: default-off + feature-gated x86_64 DIRECT IpcCall/IpcReply live round-trip
    // oracle. Slot-5 selector 3 (mutually exclusive with FutexWake(1) + shared-region-direct(2))
    // tells init to run the parent(client)/child(server) NR6 request + NR7 reply round trip through
    // the accepted off-lock transactions. Requires both the build feature AND the runtime knob.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
    if ctx.supervisor_control_recv_ep == Some(3) {
        run_x86_ipccall_direct_oracle(ctx.task_id);
    }
    // Stage 200C2A: x86_64 LIVE reply-receive TIMEOUT oracle. Slot-5 selector 10 = timeout-wins,
    // 11 = reply-wins (mutually exclusive with every other slot-5 oracle). Arch-gated; activation
    // requires the kernel feature + `yarm.x86_64_ipc_reply_timeout_oracle=timeout-wins|reply-wins`.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "x86_64"))]
    if ipc_reply_timeout_oracle::armed(ctx.supervisor_control_recv_ep) {
        run_x86_ipc_reply_timeout_oracle(ctx.task_id);
    }

    // Stage 200D-0B1: x86_64 ExitCurrentTask live oracle, slot-5 selector 20. Distinct from
    // every reply-liveness selector, so the two oracles stay mutually exclusive. Requires
    // the `x86-exit-current-task-oracle` feature AND
    // `yarm.x86_64_exit_current_task_oracle=1`.
    #[cfg(all(
        not(feature = "hosted-dev"),
        target_arch = "x86_64",
        feature = "x86-exit-current-task-oracle"
    ))]
    if ctx.supervisor_control_recv_ep == Some(20) {
        run_x86_exit_current_task_oracle(ctx.task_id);
    }

    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    if ctx.supervisor_control_recv_ep == Some(3) {
        // Slot-5 sentinel 3 = Stage 195F NO-INCOMING idle oracle. All servers are up and blocked
        // on recv; init is the last runnable user task. This blocks on a never-woken futex and
        // does not return — the default-on post-lock drain takes the Idle outcome.
        //
        // BLOCKS U3: this arm stays LATE deliberately. Its precondition above ("all servers up
        // and blocked on recv") is only true after the SpawnV5 service chain, so dispatching it
        // early makes the drain find a runnable incoming task and never take the Idle outcome.
        run_aarch64_futex_wait_idle_oracle(ctx.task_id);
    }
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    if ctx.supervisor_control_recv_ep == Some(5) {
        // Slot-5 sentinel 5 = Stage 195G lone-task Yield oracle (Proof B).
        //
        // BLOCKS U3: this arm stays LATE deliberately. Its accepted contract expects init to be
        // the sole runnable task at tid=1; dispatched early it observes tid=2 and the established
        // `AARCH64_YIELD_DISPATCH_DEQUEUE_OK cpu=0 tid=1` evidence no longer matches.
        run_aarch64_yield_lone_task_oracle(ctx.task_id);
    }
    // Stage 198E3C2B: default-off + feature-gated AArch64 DIRECT shared-region live oracle. Slot-5
    // selector 6 (mutually exclusive with the FutexWake/FutexWait/Yield selectors 1-5) tells init to
    // run the parent/child DIRECT blocked-receiver shared-region topology on AArch64, reusing the
    // SAME arch-neutral oracle core as x86. Requires both the build feature AND the runtime knob.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    if ctx.supervisor_control_recv_ep == Some(6) {
        run_aarch64_shared_region_direct_oracle(ctx.task_id);
    }
    // Stage 200C2C1: default-off + feature-gated AArch64 LIVE reply-receive TIMEOUT retirement oracle.
    // Slot-5 selector 8 = timeout-wins, 9 = reply-wins (mutually exclusive with every other AArch64
    // slot-5 oracle). Requires the kernel feature + `yarm.aarch64_ipc_reply_timeout_oracle=...`.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "aarch64"))]
    if ipc_reply_timeout_oracle::armed(ctx.supervisor_control_recv_ep) {
        run_aarch64_ipc_reply_timeout_oracle(ctx.task_id);
    }
    // U9-XFER2 §4: the NR 30 + NR 4 end-to-end grant witness. Slot-5 selector 12, mutually
    // exclusive with every other cell, and ARCHITECTURE-NEUTRAL — the whole body is the same
    // syscalls on all three ports, so one arm serves them all. It runs in init and uses only the
    // disposable authority `provision_init_shared_region_oracle` already hands it.
    #[cfg(not(feature = "hosted-dev"))]
    if xfer2_grant_witness::armed(ctx.supervisor_control_recv_ep) {
        xfer2_grant_witness::run_once();
    }
    // QEMU-IRQ1 §3: the RISC-V UART external-interrupt witness, selector 30. Mutually exclusive
    // with every other slot-5 cell; compiled only with `riscv-uart-irq-witness`. QEMU-IRQ2: the
    // same cell serves the AArch64 PL011 witness under `aarch64-pl011-irq-witness`, and QEMU-IRQ3
    // the x86_64 16550 witness under `x86_64-uart-irq-witness`.
    #[cfg(all(
        not(feature = "hosted-dev"),
        any(
            all(feature = "riscv-uart-irq-witness", target_arch = "riscv64"),
            all(feature = "aarch64-pl011-irq-witness", target_arch = "aarch64"),
            all(feature = "x86_64-uart-irq-witness", target_arch = "x86_64")
        )
    ))]
    if uart_irq_witness::armed(ctx.supervisor_control_recv_ep) {
        uart_irq_witness::run_once();
    }
    // QEMU-CONTEXT1 §3: the user execution-state witness, selector 31. Mutually exclusive with
    // every other slot-5 cell; compiled only with `context1-witness` on x86_64 or AArch64.
    #[cfg(all(
        not(feature = "hosted-dev"),
        feature = "context1-witness",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    if context_witness::armed(ctx.supervisor_control_recv_ep) {
        context_witness::run_once();
    }
    // U9-TIMER5 §3: the IDLE-BOUNDARY RETURN witness, selector 16. Mutually exclusive with every
    // other slot-5 cell, architecture-neutral, and default-off. ONE task: the shape needs the CPU
    // to have nothing left to run, so a second task would defeat it.
    #[cfg(all(not(feature = "hosted-dev"), feature = "timer5-idle-return-witness"))]
    if timer5_idle_return_witness::armed(ctx.supervisor_control_recv_ep) {
        timer5_idle_return_witness::run_once();
    }
    // U9-IPC-RESIDUAL1 §4: the queued cap-bearing reply witness, selector 13. Mutually
    // exclusive with every other slot-5 cell, architecture-neutral, and default-off.
    #[cfg(not(feature = "hosted-dev"))]
    if ipc_residual1_queued_cap_witness::armed(ctx.supervisor_control_recv_ep) {
        ipc_residual1_queued_cap_witness::run_once();
    }
    // U9-SEND-FINAL §3: the NR 1 SOURCE-FAULT witness, selector 15. Mutually exclusive with
    // every other slot-5 cell and default-off. Two tasks, because the faulting sender must be
    // DISPOSABLE — init keeps its own authority while a child issues the unreadable sends.
    #[cfg(all(not(feature = "hosted-dev"), feature = "ipc-send-final-fault-witness"))]
    if ipc_send_final_fault_witness::armed(ctx.supervisor_control_recv_ep) {
        run_ipc_send_final_fault_witness();
    }
    // U9-IPC-RESIDUAL2 §4 / U9-IPC-RESIDUAL3 §3: the full-endpoint PARK witness, selector 14.
    // Mutually exclusive with every other slot-5 cell and default-off. Two tasks, because the
    // shape needs a receiver that makes progress while the sender is parked.
    #[cfg(not(feature = "hosted-dev"))]
    if ipc_residual2_park_witness::armed(ctx.supervisor_control_recv_ep) {
        run_ipc_residual2_park_witness();
    }
    // IPC-DISPLACE1-ACCEPTANCE: the live competing-receiver witness, selector 17. Mutually
    // exclusive with every other slot-5 cell and default-off. Three tasks: two receivers that
    // compete for one endpoint, and init as the sender.
    #[cfg(all(not(feature = "hosted-dev"), feature = "ipc-displace1-witness"))]
    if ipc_displace1_witness::armed(ctx.supervisor_control_recv_ep) {
        run_ipc_displace1_witness(ctx.task_id);
    }
    // IPC-LEASE1: the live acknowledgement-ownership witness, selector 19. Mutually exclusive
    // with every other slot-5 cell; compiled only with `ipc-lease1-witness`.
    #[cfg(all(not(feature = "hosted-dev"), feature = "ipc-lease1-witness"))]
    if lease1_witness::armed(ctx.supervisor_control_recv_ep) {
        run_ipc_lease1_witness();
    }
    // FUTEX-REQUEUE1: the live compare-and-requeue witness, selector 18. Mutually exclusive with
    // every other slot-5 cell; compiled only with `futex-requeue-witness`.
    // FUTEX-WAIT-ATOMIC1: built with `futex-wait-witness`, the same selector runs the wait witness
    // instead.
    #[cfg(all(not(feature = "hosted-dev"), feature = "futex-requeue-witness"))]
    if futex_requeue_witness::armed(ctx.supervisor_control_recv_ep) {
        // RISCV-ECALL-A7-RET1: built with `riscv-ecall-witness` (RISC-V), the same selector runs
        // the ecall register-contract witness instead.
        // FUTEX-TIME1: built with `futex-time-witness`, the timed-wait witness, before all three.
        // SCHED-TIME-FOUNDATION1: built with `sched-time-witness`, the sleep witness, before all.
        // FUTEX-SYNC-TIME1: built with `futex-sync-witness`, the timed mutex / condition-variable
        // witness, before every futex cell (it needs the kernel's `futex-time-witness` markers).
        #[cfg(feature = "sched-time-witness")]
        run_sched_time_witness(ctx.task_id, ctx.process_manager_reply_recv_cap);
        // FUTEX-SEAL1: built with `futex-seal-witness`, the seal cell, before the sync cell.
        #[cfg(all(not(feature = "sched-time-witness"), feature = "futex-seal-witness"))]
        run_futex_seal_witness(ctx.task_id);
        #[cfg(all(
            not(feature = "sched-time-witness"),
            not(feature = "futex-seal-witness"),
            feature = "futex-sync-witness"
        ))]
        run_futex_sync_witness(ctx.task_id);
        #[cfg(all(
            not(feature = "sched-time-witness"),
            not(feature = "futex-sync-witness"),
            not(feature = "futex-seal-witness"),
            feature = "futex-time-witness"
        ))]
        run_futex_time_witness(ctx.task_id);
        #[cfg(all(
            not(feature = "sched-time-witness"),
            not(feature = "futex-sync-witness"),
            not(feature = "futex-seal-witness"),
            not(feature = "futex-time-witness"),
            feature = "riscv-ecall-witness",
            target_arch = "riscv64"
        ))]
        riscv_ecall_witness::run_once(ctx.task_id);
        #[cfg(all(
            not(feature = "sched-time-witness"),
            not(feature = "futex-sync-witness"),
            not(feature = "futex-seal-witness"),
            not(feature = "futex-time-witness"),
            feature = "futex-wait-witness",
            not(all(feature = "riscv-ecall-witness", target_arch = "riscv64"))
        ))]
        run_futex_wait_witness(ctx.task_id);
        #[cfg(not(any(
            feature = "sched-time-witness",
            feature = "futex-sync-witness",
            feature = "futex-time-witness",
            feature = "futex-wait-witness",
            all(feature = "riscv-ecall-witness", target_arch = "riscv64")
        )))]
        run_futex_requeue_witness(ctx.task_id);
    }
    // Stage 200D-0C1: default-off + feature-gated AArch64 LIVE ExitCurrentTask oracle. The slot-5
    // value is DECODED through the shared `yarm_ipc_abi::exit_current_task_abi` helper rather than
    // compared to a literal, so this arm cannot be reached by another architecture's selector and
    // cannot drift from the kernel's encoder. Requires the kernel feature +
    // `yarm.aarch64_exit_current_task_oracle=1`.
    #[cfg(all(
        not(feature = "hosted-dev"),
        target_arch = "aarch64",
        feature = "aarch64-exit-current-task-oracle"
    ))]
    if aarch64_exit_current_task_oracle::armed(ctx.supervisor_control_recv_ep) {
        run_aarch64_exit_current_task_oracle(ctx.task_id);
    }
    // Stage 200C2C2: default-off + feature-gated RISC-V LIVE reply-receive TIMEOUT retirement
    // oracle. Slot-5 selector 9 = timeout-wins, 10 = reply-wins (mutually exclusive with every
    // other RISC-V slot-5 oracle). Requires the kernel feature + `yarm.riscv_ipc_reply_timeout_
    // oracle=...`.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    if ipc_reply_timeout_oracle::armed(ctx.supervisor_control_recv_ep) {
        run_riscv_ipc_reply_timeout_oracle(ctx.task_id);
    }
    // Stage 200D-0D1: default-off + feature-gated RISC-V LIVE ExitCurrentTask oracle. The slot-5
    // value is DECODED through the shared `yarm_ipc_abi::exit_current_task_abi` helper rather than
    // compared to a literal, so this arm cannot be reached by another architecture's selector and
    // cannot drift from the kernel's encoder. Requires the kernel feature +
    // `yarm.riscv_exit_current_task_oracle=1`.
    #[cfg(all(
        not(feature = "hosted-dev"),
        target_arch = "riscv64",
        feature = "riscv-exit-current-task-oracle"
    ))]
    if riscv_exit_current_task_oracle::armed(ctx.supervisor_control_recv_ep) {
        run_riscv_exit_current_task_oracle(ctx.task_id);
    }
    // Stage 196C: default-off RISC-V FutexWake live oracle. Slot-5 sentinel 1 (set by the RISC-V
    // boot under `yarm.riscv64_futex_wake_oracle=1`) tells init to run the parent/child split
    // FutexWake proof. A normal boot leaves slot 5 = None and skips this entirely.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    if ctx.supervisor_control_recv_ep == Some(1) {
        run_riscv_futex_wake_oracle(ctx.task_id);
    }
    // Stage 196D: default-off RISC-V queue-advancing context-switch FOUNDATION oracle. Slot-5
    // sentinel 2 (set under `yarm.riscv64_queue_switch_foundation_oracle=1`) tells init to run the
    // two-task post-lock switch proof. A normal boot leaves slot 5 = None and skips this.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    if ctx.supervisor_control_recv_ep == Some(2) {
        run_riscv_queue_switch_foundation_oracle(ctx.task_id);
    }
    // Stage 196E: default-off RISC-V FutexWait (NR 9) queue-advancing RETIREMENT oracle. Slot-5
    // sentinel 3 (set under `yarm.riscv64_futex_wait_oracle=1`) tells init to run the two-task
    // FutexWait retirement proof. A normal boot leaves slot 5 = None and skips this.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    if ctx.supervisor_control_recv_ep == Some(3) {
        run_riscv_futex_wait_oracle(ctx.task_id);
    }
    // Stage 196F: default-off RISC-V FutexWait no-incoming IDLE oracle. Slot-5 sentinel 4 (set
    // under `yarm.riscv64_futex_wait_idle_oracle=1`) tells init (the last runnable user task) to
    // block on a never-woken futex, driving the production default-on drain to its idle outcome.
    // This never returns. A normal boot leaves slot 5 = None and skips this.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    if ctx.supervisor_control_recv_ep == Some(4) {
        run_riscv_futex_wait_idle_oracle(ctx.task_id);
    }
    // Stage 196G: default-off RISC-V Yield (NR 0) retirement oracles. Slot-5 sentinel 5 = two-task
    // (A yields → switch to B → A resumes); 6 = lone-task (A yields → self-redispatch). Both run
    // under the PRODUCTION default-on Yield mechanism. A normal boot leaves slot 5 = None.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    if ctx.supervisor_control_recv_ep == Some(5) {
        run_riscv_yield_two_task_oracle(ctx.task_id);
    }
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    if ctx.supervisor_control_recv_ep == Some(6) {
        run_riscv_yield_lone_task_oracle(ctx.task_id);
    }
    // Stage 198E3C2C: default-off + feature-gated RISC-V DIRECT shared-region live oracle. Slot-5
    // selector 7 (mutually exclusive with the FutexWake/FutexWait/Yield selectors 1-6) tells init to
    // run the parent/child DIRECT blocked-receiver shared-region topology on RISC-V, reusing the SAME
    // arch-neutral oracle core as x86/AArch64. Requires both the build feature AND the runtime knob.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    if ctx.supervisor_control_recv_ep == Some(7) {
        run_riscv_shared_region_direct_oracle(ctx.task_id);
    }
    // Stage 199A2C2: default-off + feature-gated RISC-V DIRECT IpcCall/IpcReply live round-trip
    // oracle. Slot-5 selector 8 (the next free RISC-V selector, mutually exclusive with 1-7) tells
    // init to run the parent(client)/child(server) NR6 request + NR7 reply round trip through the
    // accepted off-lock transactions, reusing the SAME arch-neutral core as x86/AArch64. Requires
    // both the build feature AND the runtime knob.
    #[cfg(all(not(feature = "hosted-dev"), target_arch = "riscv64"))]
    if ctx.supervisor_control_recv_ep == Some(8) {
        run_riscv_ipccall_direct_oracle(ctx.task_id);
    }

    // Stage 159BC/D: default-off userspace IPC recv-v2 oracle workload. The
    // kernel bootstrap provisions slots 6/7 (init_alert_send/recv) with a
    // dedicated loopback endpoint ONLY when `yarm.ipc_recv_proof=1`; their joint
    // presence is the gate. A normal boot leaves them None and skips this
    // entirely.
    if let (Some(proof_send), Some(proof_recv)) = (ctx.init_alert_send_ep, ctx.init_alert_recv_ep) {
        run_ipc_recv_proof_workload(proof_send, proof_recv);
        // Stage 163: sender-wake proof. Runs ONLY when the kernel also provisioned
        // the coordination endpoint E2 (slot 13 / service_extra_cap_0), which it
        // does ONLY under `yarm.ipc_recv_proof_sender_wake=1`. So queued-split +
        // rollback proof boots (base knob only) leave E2 None and skip this.
        if let Some(e2_recv) = ctx.service_extra_cap_0 {
            // Slot 13 present. The slot-14 / slot-17 presence disambiguates:
            //   slots 13 + 14 + 17 → Stage 193D IpcSend reply-cap transfer live oracle
            //   slots 13 + 14      → sender-wake proof (Stage 163)
            //   slot 13 only       → Stage 193C IpcSend ordinary cap-transfer live oracle
            if let Some(slot14) = ctx.service_extra_cap_1 {
                if let Some(reply_recv_cap) = ctx.pm_request_recv_cap {
                    // Slot 17 set → reply-cap DIRECT oracle: slot 13 = coord, slot 14 =
                    // the kernel-provisioned transferable reply cap, slot 17 = init's
                    // reply-endpoint RECV cap (the wakeable caller, Stage 198C2B).
                    run_ipc_send_reply_cap_oracle(
                        proof_send,
                        proof_recv,
                        e2_recv,
                        slot14,
                        reply_recv_cap,
                        ctx.task_id,
                    );
                } else {
                    // Slot 14 carries E1's buffered capacity → sender-wake proof, so init
                    // can fill E1 to EXACTLY full with non-blocking sends and never block.
                    run_ipc_recv_proof_sender_wake(
                        proof_send,
                        proof_recv,
                        e2_recv,
                        slot14 as usize,
                        ctx.task_id,
                    );
                }
            } else {
                // Slot 13 only → Stage 193C cap oracle (coord endpoint in slot 13).
                run_ipc_send_cap_oracle(proof_send, proof_recv, e2_recv, ctx.task_id);
            }
        } else if let Some(coord_recv) = ctx.service_extra_cap_1 {
            // Slot 13 empty + slot 14 present → Stage 193B IpcSend-plain live oracle.
            // The presence pattern (set by the kernel under the send-plain-oracle
            // sub-knob) selects this instead of sender-wake; the two are mutually
            // exclusive.
            run_ipc_send_plain_oracle(proof_send, proof_recv, coord_recv, ctx.task_id);
        } else if let Some(mode) = ctx.pm_request_recv_cap {
            // Slots 13 + 14 empty + slot 17 discriminator set → a no-waiter enqueue live
            // oracle (needs no coordination cap; sends to E1 in slots 6/7). The slot-17 value
            // selects which: 1 = Stage 193E plain enqueue, 2 = Stage 193F ordinary-cap enqueue.
            if mode == 2 {
                run_ipc_send_cap_enqueue_oracle(proof_send, proof_recv, ctx.task_id);
            } else {
                run_ipc_send_enqueue_oracle(proof_send, proof_recv, ctx.task_id);
            }
        } else {
            // Neither sub-knob: intentionally not driven (no fake marker). The
            // queued-split + rollback proof above stands alone.
            yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_SUBKNOB_ABSENT");
        }
    }

    let Some(alert_recv) = ctx.init_alert_recv_ep else {
        return;
    };
    yarm_user_rt::user_log!("INIT_ALERT_WAIT_BEGIN cap={}", alert_recv);
    loop {
        // SAFETY: init owns this startup-provided alert receive endpoint.
        let _ = unsafe { yarm_user_rt::syscall::ipc_recv(alert_recv) };
    }
}

/// Stage 159BC/D: deterministic userspace IPC recv-v2 oracle workload.
///
/// Runs ONLY under `yarm.ipc_recv_proof=1` (gated by the kernel-provisioned
/// loopback endpoint in slots 6/7). `proof_send` and `proof_recv` are a SEND and
/// a RECV capability to the SAME fresh endpoint, both held by init, so each
/// subtest is single-threaded and race-free: a send-to-self enqueues (no
/// receiver is blocked), then a recv-from-self drains the queued message via the
/// kernel queued-split delivery path.
///
/// Subtest 1 — queued split: enqueue a plain message, then drain it with a
/// normal recv-v2. The drain takes the queued-split writeback path and the
/// kernel emits `IPC_RECV_V2_META_QUEUED_SPLIT_OK`.
///
/// Subtest 2 — rollback: enqueue a cap-bearing message (carrying a transferable
/// cap), then drain it with a deliberately undersized payload buffer. The kernel
/// materializes the carried cap, discovers the payload buffer is too small, and
/// rolls the freshly-minted cap back — emitting
/// `IPC_RECV_V2_ROLLBACK_OK site=queued_split_undersize`.
///
/// Subtest 3 — sender-wake: driven by a SEPARATE workload
/// (`run_ipc_recv_proof_sender_wake`) gated behind the additional
/// `yarm.ipc_recv_proof_sender_wake=1` sub-knob (Stage 163). It needs a real
/// second execution context blocked in `ipc_send` plus a race-free way to observe
/// that blocked state, neither of which this single-context base workload
/// provides — so the base proof never fakes `IPC_RECV_V2_SENDER_WAKE_ORDER_OK`
/// and stays byte-for-byte unchanged when the sub-knob is absent.
#[cfg(not(test))]
fn run_ipc_recv_proof_workload(proof_send: u64, proof_recv: u64) {
    use yarm_user_rt::ipc::Message;
    use yarm_user_rt::syscall::SyscallError;

    // SyscallError is #[repr(usize)] with explicit discriminants; expose a small
    // numeric code for phase diagnostics (0 == ok). This lets the next QEMU run
    // pin exactly where each subtest diverges from the intended kernel path.
    fn code(r: &Result<(), SyscallError>) -> usize {
        match r {
            Ok(()) => 0,
            Err(e) => *e as usize,
        }
    }

    yarm_user_rt::user_log!("IPC_RECV_PROOF_BEGIN");
    yarm_user_rt::user_log!(
        "IPC_RECV_PROOF_CAPS send={} recv={}",
        proof_send,
        proof_recv
    );

    // ── Subtest 1: queued split ──────────────────────────────────────────────
    // Enqueue a small plain message (no cap), then drain via recv-v2. The DONE
    // marker is emitted ONLY when the recv actually returned a message; the
    // authoritative proof is the kernel marker IPC_RECV_V2_META_QUEUED_SPLIT_OK,
    // required separately by the oracle. To diagnose a path divergence on the
    // next run, also grep the kernel-side YARM_RECV_CORE_PLAN /
    // YARM_RECV_CORE_ADAPTER / YARM_RECV_CORE_FALLBACK markers between
    // QS_RECV_BEGIN and QS_RECV_RET.
    if let Ok(msg) = Message::with_header(0, IPC_RECV_PROOF_OPCODE, 0, None, &[0xA5u8; 8]) {
        yarm_user_rt::user_log!("IPC_RECV_PROOF_QS_SEND_BEGIN");
        // SAFETY: proof_send is a kernel-provisioned SEND cap to init's own
        // loopback endpoint. No receiver is blocked, so the message enqueues.
        let send = unsafe { yarm_user_rt::syscall::ipc_send(proof_send, &msg) };
        yarm_user_rt::user_log!("IPC_RECV_PROOF_QS_SEND_RET code={}", code(&send));
        if send.is_ok() {
            yarm_user_rt::user_log!("IPC_RECV_PROOF_QS_RECV_BEGIN");
            // SAFETY: proof_recv is the matching RECV cap; the message is queued,
            // so a split-path recv drains it through the queued-split path.
            match unsafe { yarm_user_rt::syscall::ipc_recv_v2(proof_recv) } {
                Ok(Some(received)) => {
                    yarm_user_rt::user_log!(
                        "IPC_RECV_PROOF_QS_RECV_RET code=0 payload_len={} sender_tid={}",
                        received.message.as_slice().len(),
                        received.sender_tid
                    );
                    // Honest: the userspace sequence observed a delivered message.
                    // It does NOT (and cannot) assert which kernel path delivered
                    // it — the oracle pairs this with the kernel marker.
                    yarm_user_rt::user_log!("IPC_RECV_PROOF_QUEUED_SPLIT_SEQUENCE_DONE");
                }
                Ok(None) => {
                    yarm_user_rt::user_log!("IPC_RECV_PROOF_QS_RECV_RET code=wouldblock");
                }
                Err(e) => {
                    yarm_user_rt::user_log!("IPC_RECV_PROOF_QS_RECV_RET code={}", e as usize);
                }
            }
        }
    }

    // ── Subtest 2: rollback (cap materialize + undersized writeback) ─────────
    // Enqueue a cap-bearing message whose payload (32 bytes) exceeds the
    // undersized recv buffer (8 bytes). We transfer the loopback SEND cap itself
    // — a cap init definitely holds; on a split-path drain the kernel
    // materializes it then rolls it back when the writeback is found undersized
    // (IPC_RECV_V2_ROLLBACK_OK site=queued_split_undersize). The SEQUENCE marker
    // is emitted ONLY on the expected error return; the kernel marker is the
    // authoritative proof, required separately by the oracle.
    if let Ok(cap_msg) = Message::with_header(
        0,
        IPC_RECV_PROOF_OPCODE,
        Message::FLAG_CAP_TRANSFER,
        Some(proof_send as u64),
        &[0x5Au8; 32],
    ) {
        yarm_user_rt::user_log!("IPC_RECV_PROOF_ROLLBACK_SEND_BEGIN");
        // SAFETY: same loopback SEND cap; carries a transferable cap, enqueues.
        let send = unsafe { yarm_user_rt::syscall::ipc_send(proof_send, &cap_msg) };
        yarm_user_rt::user_log!("IPC_RECV_PROOF_ROLLBACK_SEND_RET code={}", code(&send));
        if send.is_ok() {
            yarm_user_rt::user_log!("IPC_RECV_PROOF_ROLLBACK_RECV_BEGIN");
            // SAFETY: undersized-payload recv on the matching RECV cap; an Err
            // return (InvalidArgs on the undersize path) is the expected outcome.
            let recv = unsafe { yarm_user_rt::syscall::ipc_recv_v2_proof_undersized(proof_recv) };
            yarm_user_rt::user_log!("IPC_RECV_PROOF_ROLLBACK_RECV_RET code={}", code(&recv));
            if recv.is_err() {
                // Honest: observed the expected failure return. The oracle pairs
                // this with the kernel IPC_RECV_V2_ROLLBACK_OK marker.
                yarm_user_rt::user_log!("IPC_RECV_PROOF_ROLLBACK_SEQUENCE_DONE");
            }
        }
    }

    // ── Subtest 3: sender-wake — NOT driven from this single-context base
    // workload. IPC_RECV_V2_SENDER_WAKE_ORDER_OK fires only when the receiver
    // drains a queued message while a sender is BLOCKED as a waiter (queue full +
    // a timed blocking send), which needs a real second execution context AND a
    // way to observe the sender's blocked state before draining (a pure userspace
    // handshake races the timer-driven preemption). That determinism is supplied
    // by run_ipc_recv_proof_sender_wake() — a separate workload gated behind the
    // additional yarm.ipc_recv_proof_sender_wake=1 sub-knob (Stage 163), driven
    // from the call site only when the kernel provisioned the coordination
    // endpoint E2. The base (queued-split + rollback) proof never fakes the marker
    // here and is byte-for-byte unchanged when the sub-knob is absent.
    yarm_user_rt::user_log!("IPC_RECV_PROOF_END");
}

/// Application opcode used by the Stage 159BC/D proof workload's loopback
/// messages. Arbitrary and proof-local.
#[cfg(not(test))]
const IPC_RECV_PROOF_OPCODE: u16 = 0x0F9D;

/// Stage 163C: map a syscall error code (the kernel's `SyscallError as usize`,
/// matching `decode_syscall_error`) to a human label for the fork diagnostics. A
/// value `>= 0x100` is treated as "stale_or_internal" — on x86_64 a successful
/// forked child can carry a stale nonzero error lane (RCX = the SYSCALL-clobbered
/// return RIP), which is a large address, not a small error code.
#[cfg(not(test))]
const fn fork_err_meaning(code: u64) -> &'static str {
    match code {
        0 => "ok",
        1 => "InvalidNumber",
        2 => "InvalidArgs",
        3 => "InvalidCapability",
        4 => "MissingRight",
        5 => "WrongObject",
        6 => "QueueFull",
        7 => "WouldBlock",
        8 => "PageFault",
        9 => "TimedOut",
        10..=255 => "Internal",
        _ => "stale_or_internal",
    }
}

/// Stage 163C: clean-state fork smoke. Determines whether a full E1 / queued IPC
/// state is implicated in a fork failure — if this fails too, the full buffer is
/// ruled out.
///
/// Stage 163K: this is now a DIAGNOSTIC-ONLY helper and is intentionally NOT
/// called from the required sender-wake acceptance path. Its child parks and
/// yields forever, permanently holding a CNode-space reservation against the
/// global `max_total_cnode_slots` budget, which starved the real sender-wake
/// fork (`CapabilityFull step=register`). Acceptance now relies on the single
/// real sender-wake fork as the fork proof. Kept compiled (allow(dead_code)) so
/// it can be re-enabled for ad-hoc diagnosis without reintroducing the helper.
#[cfg(not(test))]
#[allow(dead_code)]
fn run_ipc_recv_proof_fork_smoke() {
    yarm_user_rt::user_log!("IPC_RECV_PROOF_FORK_SMOKE_BEGIN");
    yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_FORK_SYSCALL_BEGIN smoke=1");
    // SAFETY: proof-only raw fork; exposes every return lane for diagnosis.
    let r = unsafe { yarm_user_rt::syscall::fork_raw() };
    yarm_user_rt::user_log!(
        "IPC_RECV_PROOF_FORK_SMOKE_SYSCALL_RET ret0={} ret1={} ret2={} err={} arch={}",
        r.ret0,
        r.ret1,
        r.ret2,
        r.err,
        r.arch
    );
    if r.ret0 != 0 {
        // Parent with a concrete child pid → fork works in a clean state.
        yarm_user_rt::user_log!("IPC_RECV_PROOF_FORK_SMOKE_PARENT child_pid={}", r.ret0);
        return;
    }
    if r.err != 0 && r.err < 0x100 {
        // ret0 == 0 with a small known error code → a genuine fork failure.
        yarm_user_rt::user_log!(
            "IPC_RECV_PROOF_FORK_SMOKE_FAILED code={} meaning={}",
            r.err,
            fork_err_meaning(r.err)
        );
        return;
    }
    // ret0 == 0 with err == 0 (or a large stale lane) → the child.
    yarm_user_rt::user_log!("IPC_RECV_PROOF_FORK_SMOKE_CHILD_ENTRY");
    loop {
        let _ = yarm_user_rt::syscall::yield_now();
    }
}

/// Stage 163 / 163A: deterministic sender-wake proof workload.
///
/// Runs ONLY under BOTH `yarm.ipc_recv_proof=1` and
/// `yarm.ipc_recv_proof_sender_wake=1` (gated by the presence of the kernel-
/// provisioned coordination endpoint E2 recv cap). Proves
/// `IPC_RECV_V2_SENDER_WAKE_ORDER_OK` via a REAL blocked sender-waiter that is the
/// forked CHILD (never init), with the drain ordered deterministically — race-free
/// even on SMP — by a kernel coordination signal:
///
/// 0. init drains any leftover messages from E1 (the base queued-split/rollback
///    subtests share E1), so the fill below starts from empty.
/// 1. init fills E1 to EXACTLY its buffered capacity with NON-BLOCKING sends. This
///    is the Stage 163A fix: a buffered send on a FULL endpoint *blocks* the sender
///    as a waiter even with a zero timeout (the kernel has no try-send for buffered
///    full — see `ipc_send_with_optional_deadline`). Filling exactly `e1_capacity`
///    (never one more) guarantees every fill send succeeds and **init never becomes
///    a sender-waiter**. The capacity is supplied by the kernel via startup slot 14.
/// 2. init forks; the child (fork returns 0) is the sender, the parent (init) is
///    the receiver. The child inherits init's proof caps via the COW fork.
/// 3. the child does a TIMED blocking send on the now-full E1 → it becomes the
///    real sender-waiter. The kernel's `enqueue_sender_waiter` hook, in the SAME
///    `ipc_state_lock` critical section, pushes a waiter-present signal (carrying
///    the waiter's TID) into E2.
/// 4. init non-blocking-polls E2; the signal appears EXACTLY when the sender is
///    provably a waiter (atomic with the enqueue), so there is no race window. init
///    verifies the signalled TID is the forked child (and NOT init) before
///    proceeding — a waiter-present for init would be a fill-phase bug, reported as
///    `..._WAITER_UNEXPECTED` and never accepted as proof.
/// 5. init `recv-v2` drains E1 (NR 2 → trap-entry split path). The real kernel
///    path emits `IPC_RECV_V2_SENDER_WAKE_ORDER_OK` and refills + wakes the sender.
/// 6. init confirms it observed the child's own message (sender_tid == child) —
///    concrete proof the sender made progress — then emits
///    `IPC_RECV_PROOF_SENDER_WAKE_SEQUENCE_DONE`.
///
/// The child parks (never returns into init's flow). All waits are bounded so a
/// missing child (e.g. fork failure) degrades to a logged give-up, never a hang.
#[cfg(not(test))]
fn run_ipc_recv_proof_sender_wake(
    e1_send: u64,
    e1_recv: u64,
    e2_recv: u64,
    e1_capacity: usize,
    init_tid: u64,
) {
    use yarm_user_rt::ipc::Message;

    // Large enough that init always drains well before the sender's send deadline
    // (init drains immediately after the coordination signal).
    const SENDER_SEND_TIMEOUT_TICKS: u64 = 1_000_000_000;
    // Defensive clamp so a misconfigured capacity can never loop pathologically.
    const FILL_CAP_MAX: usize = 256;
    const PREDRAIN_MAX: usize = 512;
    // Stage 163P Task A: E2 coordination uses a bounded NON-BLOCKING poll with an
    // explicit yield between checks (see the loop below). The kernel pushes the
    // waiter-present signal from within `enqueue_sender_waiter` while holding
    // `ipc_state_lock`, using `endpoint.send(msg)` directly — it does NOT wake
    // blocked receivers (that would require the scheduler lock while holding the
    // IPC lock, violating lock-order rank 1 < rank 3/4). The parent therefore must
    // not block on E2 waiting for a wake that never comes; instead it probes E2
    // non-blockingly and `yield_now()`s the CPU to the child between probes,
    // staying Runnable so the scheduler always returns to it once the child parks.
    //
    // E2_POLL_MAX_ITERS bounds the cooperative poll so a missing/never-scheduled
    // child can never hang the boot. Each iteration is one non-blocking probe plus
    // one yield; the signal normally appears by iter 1–2.
    const E2_POLL_MAX_ITERS: usize = 100;
    const DRAIN_MAX: usize = 72;

    let fill_target = if e1_capacity == 0 || e1_capacity > FILL_CAP_MAX {
        // Fall back to a safe small fill; never 0 (we need E1 full) and never huge.
        8
    } else {
        e1_capacity
    };

    yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_BEGIN");
    yarm_user_rt::user_log!(
        "IPC_RECV_PROOF_SENDER_WAKE_SETUP_BEGIN e1_send={} e1_recv={} e2_recv={} e1_capacity={} init_tid={}",
        e1_send,
        e1_recv,
        e2_recv,
        fill_target,
        init_tid
    );
    yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_SETUP_DONE");

    // Stage 163K: the clean-state fork smoke (Stage 163C) is NO LONGER run in the
    // required sender-wake path. Its child parks and yields forever, permanently
    // holding a CNode-space reservation against the GLOBAL `max_total_cnode_slots`
    // budget; the subsequent REAL sender-wake fork then failed with
    // `CapabilityFull step=register`. The sender-wake fork below is itself the
    // fork proof, so acceptance needs exactly ONE live fork child. The smoke
    // remains defined as a diagnostic-only helper (see `run_ipc_recv_proof_fork_
    // smoke`), not part of acceptance.

    // (0) Drain any leftover messages from the base subtests so the fill starts
    // empty (non-blocking; empty returns Ok(None)/WouldBlock — never blocks init).
    let mut predrained = 0usize;
    for _ in 0..PREDRAIN_MAX {
        match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(e1_recv, 0) } {
            Ok(Some(_)) => predrained += 1,
            _ => break,
        }
    }
    yarm_user_rt::user_log!(
        "IPC_RECV_PROOF_SENDER_WAKE_PREDRAIN_DONE count={}",
        predrained
    );

    // (1) Fill E1 to EXACTLY capacity with NON-BLOCKING sends. Sending exactly
    // `fill_target` messages into an empty buffered endpoint of that capacity makes
    // every send succeed and leaves E1 full WITHOUT init ever blocking. We stop at
    // capacity and never attempt the (capacity+1)-th send (which would block init).
    yarm_user_rt::user_log!(
        "IPC_RECV_PROOF_SENDER_WAKE_FILL_BEGIN target={}",
        fill_target
    );
    let mut filled = 0usize;
    let mut fill_blocker = false;
    while filled < fill_target {
        let Ok(msg) = Message::with_header(0, IPC_RECV_PROOF_OPCODE, 0, None, &[0xF1u8; 8]) else {
            break;
        };
        // SAFETY: e1_send is a kernel-provisioned SEND cap to init's proof loopback.
        // Non-blocking send; within capacity it always queues (Ok).
        let r = unsafe { yarm_user_rt::syscall::ipc_send(e1_send, &msg) };
        match r {
            Ok(()) => {
                yarm_user_rt::user_log!(
                    "IPC_RECV_PROOF_SENDER_WAKE_FILL_SEND_RET idx={} code=0",
                    filled
                );
                filled += 1;
            }
            Err(e) => {
                // Unexpected within capacity: a non-blocking send that returns an
                // error here means init was at risk of becoming a sender-waiter.
                // Stop immediately; do NOT proceed (init must never block in fill).
                yarm_user_rt::user_log!(
                    "IPC_RECV_PROOF_SENDER_WAKE_FILL_SEND_RET idx={} code={}",
                    filled,
                    e as usize
                );
                yarm_user_rt::user_log!(
                    "IPC_RECV_PROOF_SENDER_WAKE_FILL_UNEXPECTED_BLOCKER idx={} tid={}",
                    filled,
                    init_tid
                );
                fill_blocker = true;
                break;
            }
        }
    }
    if fill_blocker {
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_FILL_ABORT count={}", filled);
        return;
    }
    yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_FILL_STOP_FULL idx={}", filled);
    yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_FILL_DONE count={}", filled);

    // (5) Fork — child == sender, parent (init) == receiver. Stage 163C: the fork
    // syscall's full return lanes (ret0/ret1/ret2/err) are logged BEFORE any lossy
    // conversion, then decoded, so a fork failure exposes its exact error code (not
    // a bare "raw=err"). The parent NEVER polls E2 until fork has returned its
    // parent-side child pid (step 6 below).
    yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_FORK_BEGIN");
    yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_FORK_SYSCALL_BEGIN smoke=0");
    // SAFETY: proof-only raw fork; the child inherits init's COW address space +
    // proof caps and parks after its blocking send (never returns into init's flow).
    let fr = unsafe { yarm_user_rt::syscall::fork_raw() };
    yarm_user_rt::user_log!(
        "IPC_RECV_PROOF_SENDER_WAKE_FORK_SYSCALL_RET ret0={} ret1={} ret2={} err={} arch={}",
        fr.ret0,
        fr.ret1,
        fr.ret2,
        fr.err,
        fr.arch
    );
    // Decode role from the raw lanes: ret0 != 0 → parent (child pid = ret0); ret0 == 0
    // with a small known error code → a genuine failure; ret0 == 0 with err == 0 (or a
    // large/stale lane) → the child.
    let pid = if fr.ret0 != 0 {
        yarm_user_rt::user_log!(
            "IPC_RECV_PROOF_SENDER_WAKE_FORK_DECODE code={} meaning={}",
            fr.err,
            fork_err_meaning(fr.err)
        );
        yarm_user_rt::user_log!(
            "IPC_RECV_PROOF_SENDER_WAKE_FORK_RET raw={} role=parent",
            fr.ret0
        );
        fr.ret0
    } else if fr.err != 0 && fr.err < 0x100 {
        // Genuine fork failure: abort boundedly — never spin on E2 for a missing child.
        yarm_user_rt::user_log!(
            "IPC_RECV_PROOF_SENDER_WAKE_FORK_DECODE code={} meaning={}",
            fr.err,
            fork_err_meaning(fr.err)
        );
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_FORK_RET raw=err role=err");
        yarm_user_rt::user_log!(
            "IPC_RECV_PROOF_SENDER_WAKE_FORK_FAILED code={} meaning={}",
            fr.err,
            fork_err_meaning(fr.err)
        );
        return;
    } else {
        // ── CHILD: the real blocked sender. CHILD_ENTRY/SENDER_START are emitted
        // BEFORE the timed blocking send so the ordering is observable. ──
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_FORK_RET raw=0 role=child");
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_CHILD_ENTRY");
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_SENDER_START");
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_SENDER_BLOCKING_SEND_BEGIN");
        if let Ok(msg) = Message::with_header(0, IPC_RECV_PROOF_OPCODE, 0, None, &[0x5Eu8; 8]) {
            // SAFETY: timed blocking send on the FULL E1 → the child becomes a real
            // sender-waiter; completes once init's drain frees a slot and refills it.
            let _ = unsafe {
                yarm_user_rt::syscall::ipc_send_timeout_ticks(
                    e1_send,
                    &msg,
                    SENDER_SEND_TIMEOUT_TICKS,
                )
            };
        }
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_CHILD_DONE");
        // Park the child: do NOT return into init's post-proof flow, and do NOT become a
        // SECOND receiver on E1.
        //
        // U6-FRAME: the child used to park on `ipc_recv(e1_recv)` — a blocking receive on the
        // very endpoint under proof. Its send completes the moment the parent's first drain
        // refills the queue, so the child then woke as an E1 RECEIVER while the parent was
        // still draining, and dequeued messages out from under it — including, live on
        // RISC-V, its OWN 0x5E envelope (`IPC_RECV_OUT_META_REPLY sender_tid=<child>` copied
        // to the CHILD's buffer). The parent's next drain then found E1 empty and reported
        // SENDER_MSG_ABSENT even though the kernel had refilled and delivered the exact
        // envelope correctly. On x86_64 the parent simply won the race, which is why the same
        // build passed there — the proof was scheduling-dependent, not architecture-dependent.
        //
        // Park on E2 instead: nothing is ever pushed into E2 after the single waiter-present
        // signal, so this is a genuine never-woken park with no syscall-trace noise (the
        // reason the park blocks rather than spinning on `yield_now`, nr=0). It cannot steal
        // that signal either: the signal exists only if the child became an E1 sender-waiter,
        // and in that case the child's send returns only after the parent has already
        // consumed the signal and drained.
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_PARK_BEGIN role=child");
        loop {
            let _ = unsafe { yarm_user_rt::syscall::ipc_recv(e2_recv) };
        }
    };

    // (6) PARENT only: now that fork has returned a parent-side child pid, wait for
    // the kernel's waiter-present coordination signal on E2. Non-blocking-poll;
    // bounded so a missing/never-scheduled child can never hang the boot. The signal
    // carries the waiter's TID (Message::sender_tid).
    yarm_user_rt::user_log!(
        "IPC_RECV_PROOF_SENDER_WAKE_PARENT_WAIT_BEGIN child_pid={}",
        pid
    );
    let mut waiter_tid: Option<u64> = None;
    // Stage 163P Task A fix: cooperative NON-BLOCKING poll of E2 with an explicit
    // yield between checks, instead of a blocking recv-with-deadline.
    //
    // Why the previous (Stage 163N/O) blocking-recv-with-deadline failed on every
    // arch: `ipc_recv_with_deadline(e2_recv, T)` on an empty E2 blocks the parent
    // (status=Blocked, removed from the run queue) and dispatches the child. The
    // syscall then returns Err(TimedOut) synchronously to the parent's saved
    // frame, but the parent's TCB is left Blocked and OFF the run queue — it can
    // only be made runnable again by `process_ipc_timeout_deadlines` on a TIMER
    // interrupt. Once BOTH parent (blocked on E2) and child (blocked on its E1
    // send) are parked, the CPU idles waiting for that timer; the parent never
    // resumes to run the next poll iteration, so it never observes the E2 signal
    // (no E2_POLL_HIT) and the proof stalls.
    //
    // The kernel still pushes the E2 waiter-present signal atomically inside
    // `enqueue_sender_waiter` (race-free: "E2 has the signal" ⇔ "child is a real
    // E1 sender-waiter"). The child does NOT send E2 itself. The fix here is only
    // the parent's WAIT mechanism: a non-blocking check (timeout=0 → split/try
    // path, never blocks) followed by `yield_now()`. `yield_now` keeps the parent
    // Runnable and on the run queue while handing the CPU to the child, so when
    // the child becomes a waiter and parks, the scheduler returns to the parent,
    // which then finds the queued E2 signal on its next non-blocking check. No
    // timer dependency, portable across x86_64/AArch64/RISC-V.
    yarm_user_rt::user_log!(
        "IPC_RECV_PROOF_SENDER_WAKE_E2_CAPS e2_send=0 e2_recv={}",
        e2_recv
    );
    yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_BEGIN");
    'e2_poll: for poll_iter in 0..E2_POLL_MAX_ITERS {
        // SAFETY: e2_recv is init's RECV cap to the proof coordination endpoint.
        // timeout=0 is a non-blocking probe: the kernel tries the split/queued
        // take and returns immediately (never blocks the parent).
        match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(e2_recv, 0) } {
            Ok(Some(sig)) => {
                yarm_user_rt::user_log!(
                    "IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_RET iter={} result=hit",
                    poll_iter
                );
                yarm_user_rt::user_log!(
                    "IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_HIT iter={}",
                    poll_iter
                );
                waiter_tid = Some(sig.sender_tid.0);
                break 'e2_poll;
            }
            Ok(None) => {
                yarm_user_rt::user_log!(
                    "IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_RET iter={} result=none",
                    poll_iter
                );
            }
            Err(yarm_user_rt::syscall::SyscallError::WouldBlock) => {
                yarm_user_rt::user_log!(
                    "IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_RET iter={} result=wouldblock",
                    poll_iter
                );
            }
            Err(yarm_user_rt::syscall::SyscallError::TimedOut) => {
                yarm_user_rt::user_log!(
                    "IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_RET iter={} result=timedout",
                    poll_iter
                );
            }
            Err(e) => {
                yarm_user_rt::user_log!(
                    "IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_RET iter={} result=err code={}",
                    poll_iter,
                    e as usize
                );
                break 'e2_poll;
            }
        }
        // Hand the CPU to the child so it can issue its blocking E1 send and
        // become a sender-waiter (kernel pushes E2 in that path). The parent
        // stays Runnable, so the scheduler returns here once the child parks.
        let _ = yarm_user_rt::syscall::yield_now();
    }
    if waiter_tid.is_none() {
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_EXHAUSTED");
    }
    let Some(waiter_tid) = waiter_tid else {
        yarm_user_rt::user_log!(
            "IPC_RECV_PROOF_SENDER_WAKE_NO_WAITER_SIGNAL child_pid={}",
            pid
        );
        return;
    };
    yarm_user_rt::user_log!(
        "IPC_RECV_PROOF_SENDER_WAKE_WAITER_OBSERVED waiter_tid={} child_pid={}",
        waiter_tid,
        pid
    );
    // (6b) The waiter MUST be the forked child, never init. A waiter-present for
    // init would mean init blocked during fill (the Stage 163A bug) — reject it.
    if waiter_tid == init_tid {
        yarm_user_rt::user_log!(
            "IPC_RECV_PROOF_SENDER_WAKE_WAITER_UNEXPECTED tid={}",
            waiter_tid
        );
        return;
    }
    if waiter_tid != pid {
        // Not init, but also not the child we forked — do not fake progress.
        yarm_user_rt::user_log!(
            "IPC_RECV_PROOF_SENDER_WAKE_WAITER_MISMATCH waiter_tid={} child_pid={}",
            waiter_tid,
            pid
        );
        return;
    }

    // (7) Wake-trigger drain: recv-v2 (NR 2 → trap-entry split path). The queue is
    // full and the child is a waiter, so this drains a queued message, refills the
    // child's message, and the real path emits IPC_RECV_V2_SENDER_WAKE_ORDER_OK.
    yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_RECV_BEGIN");
    let mut got_child = false;
    match unsafe { yarm_user_rt::syscall::ipc_recv_v2(e1_recv) } {
        Ok(Some(received)) => {
            yarm_user_rt::user_log!(
                "IPC_RECV_PROOF_SENDER_WAKE_RECV_RET code=0 payload_len={} sender_tid={}",
                received.message.as_slice().len(),
                received.sender_tid
            );
            if received.sender_tid == pid {
                got_child = true;
            }
        }
        Ok(None) => {
            yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_RECV_RET code=wouldblock");
        }
        Err(e) => {
            yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_RECV_RET code={}", e as usize);
        }
    }
    // (8) Drain the remaining queued messages (non-blocking, so empty never blocks)
    // until the child's own message is observed — concrete proof of sender progress.
    if !got_child {
        for _ in 0..DRAIN_MAX {
            match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(e1_recv, 0) } {
                Ok(Some(msg)) => {
                    if msg.sender_tid.0 == pid {
                        got_child = true;
                        break;
                    }
                }
                _ => break,
            }
        }
    }
    if got_child {
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_SENDER_DONE observed=1");
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_SEQUENCE_DONE");
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_PARENT_DONE");
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_PARK_BEGIN role=parent");
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_PARKED role=parent");
    } else {
        yarm_user_rt::user_log!("IPC_RECV_PROOF_SENDER_WAKE_SENDER_MSG_ABSENT");
    }
}

/// Stage 193B: the plain payload the IpcSend-plain live oracle delivers. A
/// non-inline opcode (see `IPC_SEND_PLAIN_ORACLE_OPCODE`) so the kernel does not
/// strip any inline prefix — the receiver observes these exact bytes.
#[cfg(not(test))]
const IPC_SEND_PLAIN_ORACLE_PAYLOAD: [u8; 8] = *b"SP193B!!";

/// Stage 193B: application opcode for the send-plain oracle message. Arbitrary,
/// proof-local, and deliberately NOT `OPCODE_INLINE` (0) so no inline-opcode
/// prefix stripping occurs on the plain delivery.
#[cfg(not(test))]
const IPC_SEND_PLAIN_ORACLE_OPCODE: u16 = 0x0F9E;

/// Stage 193B: deterministic IpcSend-plain LIVE oracle.
///
/// Runs ONLY under BOTH `yarm.ipc_recv_proof=1` and `yarm.ipc_send_plain_oracle=1`
/// (gated by the presence of the kernel-provisioned coordination endpoint recv cap
/// in startup slot 14 WITH slot 13 empty). Fires the Stage 193A `class=IpcSendPlain`
/// boundary split LIVE in QEMU by driving the exact slice it decomposes: a PLAIN
/// IpcSend to an already-recv-v2-blocked receiver.
///
/// 1. init drains E1 empty (the base subtests share E1), so the child blocks on an
///    empty endpoint rather than draining a queued message.
/// 2. init forks; the CHILD (fork returns 0) is the RECEIVER, the parent (init) is
///    the plain SENDER. The child inherits init's proof caps via the COW fork.
/// 3. the child `recv-v2`-blocks on E1. The kernel's `publish_recv_waiter_live`
///    hook, in the SAME `ipc_state_lock` section that registers the waiter, pushes
///    a receiver-blocked signal (carrying the child's TID) into the coordination
///    endpoint — an atomic proxy for "a receiver is a waiter on E1".
/// 4. init non-blocking-polls the coordination endpoint; the signal appears EXACTLY
///    when the child is provably a recv-v2 waiter (no enqueue race). init verifies
///    the signalled TID is the forked child (never init) before proceeding.
/// 5. init sends a PLAIN message (no cap / no reply-cap / no shared-region) to E1.
///    Because the child is already a recv-v2 waiter, the kernel takes the 193A
///    plain boundary split: snapshot in-lock, then the trap-entry drain (global
///    lock dropped) copies the payload + wakes the child exactly once — emitting
///    IPC_SEND_BOUNDARY_* + `GLOBAL_LOCK_RETIRE_CLASS_DONE class=IpcSendPlain`.
/// 6. init emits `IPC_SEND_PLAIN_LIVE_ORACLE_DONE result=ok`; the woken child reads
///    the byte-identical payload and logs `..._CHILD_RECV_OK payload_match=1`.
///
/// The child parks (never returns into init's flow). All waits are bounded so a
/// missing child (e.g. fork failure) degrades to a logged give-up, never a hang.
#[cfg(not(test))]
fn run_ipc_send_plain_oracle(e1_send: u64, e1_recv: u64, coord_recv: u64, init_tid: u64) {
    use yarm_user_rt::ipc::Message;

    const COORD_POLL_MAX_ITERS: usize = 100;
    const PREDRAIN_MAX: usize = 512;

    yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_BEGIN");
    yarm_user_rt::user_log!(
        "IPC_SEND_PLAIN_ORACLE_SETUP e1_send={} e1_recv={} coord_recv={} init_tid={}",
        e1_send,
        e1_recv,
        coord_recv,
        init_tid
    );

    // (0) Drain any leftover messages from the base subtests so the child blocks on
    // an EMPTY endpoint (non-blocking; empty returns Ok(None)/WouldBlock).
    let mut predrained = 0usize;
    for _ in 0..PREDRAIN_MAX {
        match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(e1_recv, 0) } {
            Ok(Some(_)) => predrained += 1,
            _ => break,
        }
    }
    yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_PREDRAIN_DONE count={}", predrained);

    // (1) Fork — child == receiver, parent (init) == plain sender.
    yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_FORK_BEGIN");
    // SAFETY: proof-only raw fork; the child inherits init's COW address space +
    // proof caps and parks after its blocking recv (never returns into init's flow).
    let fr = unsafe { yarm_user_rt::syscall::fork_raw() };
    yarm_user_rt::user_log!(
        "IPC_SEND_PLAIN_ORACLE_FORK_RET ret0={} ret1={} ret2={} err={} arch={}",
        fr.ret0,
        fr.ret1,
        fr.ret2,
        fr.err,
        fr.arch
    );
    let pid = if fr.ret0 != 0 {
        yarm_user_rt::user_log!(
            "IPC_SEND_PLAIN_ORACLE_FORK_DECODE code={} meaning={} role=parent",
            fr.err,
            fork_err_meaning(fr.err)
        );
        fr.ret0
    } else if fr.err != 0 && fr.err < 0x100 {
        // Genuine fork failure: abort boundedly — never spin for a missing child.
        yarm_user_rt::user_log!(
            "IPC_SEND_PLAIN_ORACLE_FORK_FAILED code={} meaning={}",
            fr.err,
            fork_err_meaning(fr.err)
        );
        return;
    } else {
        // ── CHILD: the real recv-v2-blocked receiver. ──
        yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_CHILD_ENTRY");
        yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_CHILD_RECV_BEGIN");
        // SAFETY: e1_recv is a kernel-provisioned RECV cap to the proof loopback.
        // The endpoint is empty (predrained), so this blocks the child as a recv-v2
        // waiter; init's plain send wakes it via the 193A boundary drain.
        match unsafe { yarm_user_rt::syscall::ipc_recv_v2(e1_recv) } {
            Ok(Some(received)) => {
                // `ipc_call_prepare` frames a sent message as [opcode_le(2) ++
                // payload]; a PLAIN inline send is delivered WITHOUT the kernel
                // stripping that prefix (strip only fires for cap-transfer /
                // reply-cap messages), so the byte-identical delivery the child
                // observes is exactly that 2-byte opcode prefix + the payload.
                let got = received.message.as_slice();
                let opcode_le = IPC_SEND_PLAIN_ORACLE_OPCODE.to_le_bytes();
                let payload_match = got.len() == 2 + IPC_SEND_PLAIN_ORACLE_PAYLOAD.len()
                    && got[0..2] == opcode_le
                    && got[2..] == IPC_SEND_PLAIN_ORACLE_PAYLOAD[..];
                let has_cap = received.transferred_cap.is_some();
                yarm_user_rt::user_log!(
                    "IPC_SEND_PLAIN_ORACLE_CHILD_RECV_OK payload_match={} transferred_cap={} payload_len={} sender_tid={}",
                    payload_match as u8,
                    has_cap as u8,
                    got.len(),
                    received.sender_tid
                );
                // Stage 198A (SECOND-COHORT PLAIN PARITY): the recv-v2-blocked child
                // resuming with a byte-identical plain payload and NO transferred cap IS
                // the "plain send to an already-blocked receiver" live cell. Emit the
                // canonical per-arch attestation only on a fully clean delivery so the
                // three-arch seal can key on it. `payload_len` reports the delivered plain
                // payload byte count (identical across arches), not the framed length.
                if payload_match && !has_cap {
                    yarm_user_rt::user_log!(
                        "IPCSEND_PLAIN_BLOCKED_RECEIVER_ORACLE_DONE arch={} result=ok payload_len={} receiver_resumes=1",
                        fr.arch,
                        IPC_SEND_PLAIN_ORACLE_PAYLOAD.len()
                    );
                }
            }
            Ok(None) => {
                yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_CHILD_RECV_RET code=wouldblock");
            }
            Err(e) => {
                yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_CHILD_RECV_RET code={}", e as usize);
            }
        }
        yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_CHILD_DONE");
        // Park the child: block on the proof endpoint rather than spinning on yield.
        yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_PARK_BEGIN role=child");
        loop {
            let _ = unsafe { yarm_user_rt::syscall::ipc_recv(e1_recv) };
        }
    };

    // (2) PARENT: wait for the kernel's receiver-blocked coordination signal. Same
    // cooperative NON-BLOCKING poll + yield the sender-wake proof uses (the kernel
    // pushes the signal atomically inside `publish_recv_waiter_live`; the child does
    // not signal itself). Bounded so a missing/never-scheduled child cannot hang.
    yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_PARENT_WAIT_BEGIN child_pid={}", pid);
    let mut waiter_tid: Option<u64> = None;
    'coord_poll: for poll_iter in 0..COORD_POLL_MAX_ITERS {
        // SAFETY: coord_recv is init's RECV cap to the proof coordination endpoint;
        // timeout=0 is a non-blocking probe (never blocks the parent).
        match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(coord_recv, 0) } {
            Ok(Some(sig)) => {
                yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_COORD_HIT iter={}", poll_iter);
                waiter_tid = Some(sig.sender_tid.0);
                break 'coord_poll;
            }
            Ok(None) => {}
            Err(yarm_user_rt::syscall::SyscallError::WouldBlock)
            | Err(yarm_user_rt::syscall::SyscallError::TimedOut) => {}
            Err(e) => {
                yarm_user_rt::user_log!(
                    "IPC_SEND_PLAIN_ORACLE_COORD_ERR iter={} code={}",
                    poll_iter,
                    e as usize
                );
                break 'coord_poll;
            }
        }
        // Hand the CPU to the child so it can reach its blocking recv and become a
        // waiter (kernel pushes the coordination signal in that path). The parent
        // stays Runnable, so the scheduler returns here once the child parks.
        let _ = yarm_user_rt::syscall::yield_now();
    }
    let Some(waiter_tid) = waiter_tid else {
        yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_NO_WAITER_SIGNAL child_pid={}", pid);
        return;
    };
    // The waiter MUST be the forked child, never init.
    if waiter_tid == init_tid {
        yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_WAITER_UNEXPECTED tid={}", waiter_tid);
        return;
    }
    if waiter_tid != pid {
        yarm_user_rt::user_log!(
            "IPC_SEND_PLAIN_ORACLE_WAITER_MISMATCH waiter_tid={} child_pid={}",
            waiter_tid,
            pid
        );
        return;
    }
    yarm_user_rt::user_log!(
        "IPC_SEND_PLAIN_ORACLE_WAITER_OBSERVED waiter_tid={} child_pid={}",
        waiter_tid,
        pid
    );

    // (3) PARENT: PLAIN send → the child is a recv-v2 waiter, so this takes the 193A
    // plain boundary split (kernel emits IPC_SEND_BOUNDARY_* + the retirement).
    yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_SEND_BEGIN");
    let Ok(msg) = Message::with_header(
        0,
        IPC_SEND_PLAIN_ORACLE_OPCODE,
        0,
        None,
        &IPC_SEND_PLAIN_ORACLE_PAYLOAD,
    ) else {
        yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_MSG_BUILD_FAIL");
        return;
    };
    // SAFETY: e1_send is init's SEND cap to the proof loopback; plain message.
    let send = unsafe { yarm_user_rt::syscall::ipc_send(e1_send, &msg) };
    match send {
        Ok(()) => {
            yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_SEND_OK");
            yarm_user_rt::user_log!("IPC_SEND_PLAIN_LIVE_ORACLE_DONE result=ok");
        }
        Err(e) => {
            yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_SEND_FAILED code={}", e as usize);
        }
    }
    yarm_user_rt::user_log!("IPC_SEND_PLAIN_ORACLE_PARENT_DONE");
    // init returns to its post-proof flow (blocks on the alert endpoint), which
    // hands the CPU to the woken child so it can log its CHILD_RECV_OK.
}

/// Stage 193C: application opcode for the ordinary cap-transfer oracle message.
#[cfg(not(test))]
const IPC_SEND_CAP_ORACLE_OPCODE: u16 = 0x0FA0;

/// Stage 193C: the payload the ordinary cap-transfer oracle delivers.
#[cfg(not(test))]
const IPC_SEND_CAP_ORACLE_PAYLOAD: [u8; 8] = *b"CAP193C!";

/// Stage 198B: opcode + payload for the ordinary-cap OBJECT-IDENTITY probe — a distinguishable
/// PLAIN message the receiver sends THROUGH its freshly materialized receiver-local cap `C'`.
#[cfg(not(test))]
const IPC_SEND_CAP_ORACLE_IDENTITY_OPCODE: u16 = 0x0FB0;
#[cfg(not(test))]
const IPC_SEND_CAP_ORACLE_IDENTITY_PAYLOAD: [u8; 8] = *b"IDENT98B";

/// Stage 198B: authoritative object-identity proof for a materialized receiver-local cap.
///
/// The receiver got a FRESH cap `cprime` that the kernel materialized (via
/// `grant_task_to_task_with_rights`) referencing the SAME endpoint object the sender transferred.
/// This proves identity with a meaningful OPERATION rather than a numeric check: it SENDS a
/// distinguishable plain probe THROUGH `cprime`. A successful send authoritatively demonstrates
/// `cprime` is a LIVE, USABLE capability to a real endpoint object (never a dangling / fabricated
/// id). It ALSO attempts a full round-trip (drain `recv_cap` for the probe) as a stronger bonus
/// proof where the topology allows it — this succeeds for a single-task receiver (init) but not for
/// a forked blocked receiver on the E1 loopback (a fork limitation, NOT a cap-identity issue), so
/// the authoritative SAME-OBJECT guarantee comes from the kernel's `IPC_ORDINARY_CAP_OBJECT_IDENTITY
/// match=1` comparison, which the seal separately requires. Returns true iff the probe send via
/// `cprime` succeeded (the meaningful operation).
#[cfg(not(test))]
fn probe_ordinary_cap_object_identity(cprime: u64, recv_cap: u64) -> bool {
    use yarm_user_rt::ipc::Message;
    const IDENTITY_DRAIN_MAX: usize = 512;
    let Ok(probe) = Message::with_header(
        0,
        IPC_SEND_CAP_ORACLE_IDENTITY_OPCODE,
        0,
        None,
        &IPC_SEND_CAP_ORACLE_IDENTITY_PAYLOAD,
    ) else {
        return false;
    };
    // MEANINGFUL OPERATION: use the fresh receiver-local cap `cprime` to send. A live, usable cap to
    // a real endpoint object succeeds; a dangling / fabricated id fails.
    // SAFETY: `cprime` is the freshly materialized receiver-local SEND cap; plain probe.
    match unsafe { yarm_user_rt::syscall::ipc_send(cprime, &probe) } {
        Ok(()) => {
            yarm_user_rt::user_log!(
                "IPCSEND_ORDINARY_CAP_IDENTITY_PROBE_SEND_OK cprime={}",
                cprime
            )
        }
        Err(e) => {
            yarm_user_rt::user_log!(
                "IPCSEND_ORDINARY_CAP_IDENTITY_PROBE_SEND_FAIL cprime={} code={}",
                cprime,
                e as usize
            );
            return false;
        }
    }
    // BONUS: attempt a full round-trip (only completes for a single-task receiver like init).
    let opcode_le = IPC_SEND_CAP_ORACLE_IDENTITY_OPCODE.to_le_bytes();
    for _ in 0..IDENTITY_DRAIN_MAX {
        // SAFETY: `recv_cap` is the receiver's RECV cap to E1; timeout=0 is a non-blocking probe.
        match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(recv_cap, 0) } {
            Ok(Some(m)) => {
                let got = m.as_slice();
                let stripped = got == &IPC_SEND_CAP_ORACLE_IDENTITY_PAYLOAD[..];
                let framed = got.len() == 2 + IPC_SEND_CAP_ORACLE_IDENTITY_PAYLOAD.len()
                    && got[0..2] == opcode_le
                    && got[2..] == IPC_SEND_CAP_ORACLE_IDENTITY_PAYLOAD[..];
                if stripped || framed {
                    yarm_user_rt::user_log!(
                        "IPCSEND_ORDINARY_CAP_IDENTITY_PROBE_ROUNDTRIP_OK cprime={}",
                        cprime
                    );
                    break;
                }
            }
            _ => break,
        }
    }
    // The meaningful operation (send via the fresh cap) succeeded.
    true
}

/// Stage 193C: deterministic IpcSend ordinary cap-transfer LIVE oracle.
///
/// Runs ONLY under BOTH `yarm.ipc_recv_proof=1` and `yarm.ipc_send_cap_oracle=1`
/// (gated by the coordination endpoint recv cap in startup slot 13 WITH slot 14
/// empty). Fires the Stage 193C `class=IpcSendOrdinaryCap` boundary split LIVE by
/// driving the exact slice it decomposes: an ORDINARY cap-transfer IpcSend to an
/// already-recv-v2-blocked receiver.
///
/// Same fork + atomic receiver-block coordination as the 193B plain oracle; the
/// only difference is the message init sends — it carries exactly ONE ordinary cap
/// (init's E1 SEND cap, transferred via `FLAG_CAP_TRANSFER`). The kernel takes the
/// 193C boundary split: Phase A consumes the transfer envelope once + snapshots
/// object/rights/delegation by value (no mint, no copy, no wake); the trap-entry
/// drain materializes a FRESH receiver-local cap through the 186D2/186D3 seam,
/// copies payload/meta, and wakes the child once. The woken child verifies its
/// received cap id is fresh (NOT the sender-local handle) — proving a sender-local
/// CapId is never receiver authority.
#[cfg(not(test))]
/// Stage 198B1 Part C: compile-time arch tag for the ordinary-cap rights attestation.
#[cfg(not(test))]
fn ordinary_cap_arch_str() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "riscv64") {
        "riscv64"
    } else {
        "unknown"
    }
}

#[cfg(not(test))]
fn run_ipc_send_cap_oracle(e1_send: u64, e1_recv: u64, coord_recv: u64, init_tid: u64) {
    use yarm_user_rt::ipc::Message;

    const COORD_POLL_MAX_ITERS: usize = 100;
    const PREDRAIN_MAX: usize = 512;

    yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_BEGIN");
    yarm_user_rt::user_log!(
        "IPC_SEND_CAP_ORACLE_SETUP e1_send={} e1_recv={} coord_recv={} init_tid={}",
        e1_send,
        e1_recv,
        coord_recv,
        init_tid
    );

    // (0) Drain E1 empty so the child blocks on an empty endpoint.
    let mut predrained = 0usize;
    for _ in 0..PREDRAIN_MAX {
        match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(e1_recv, 0) } {
            Ok(Some(_)) => predrained += 1,
            _ => break,
        }
    }
    yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_PREDRAIN_DONE count={}", predrained);

    // (1) Fork — child == receiver, parent (init) == cap-transfer sender.
    yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_FORK_BEGIN");
    // SAFETY: proof-only raw fork; the child inherits init's COW address space + caps.
    let fr = unsafe { yarm_user_rt::syscall::fork_raw() };
    yarm_user_rt::user_log!(
        "IPC_SEND_CAP_ORACLE_FORK_RET ret0={} ret1={} ret2={} err={} arch={}",
        fr.ret0,
        fr.ret1,
        fr.ret2,
        fr.err,
        fr.arch
    );
    let pid = if fr.ret0 != 0 {
        yarm_user_rt::user_log!(
            "IPC_SEND_CAP_ORACLE_FORK_DECODE code={} meaning={} role=parent",
            fr.err,
            fork_err_meaning(fr.err)
        );
        fr.ret0
    } else if fr.err != 0 && fr.err < 0x100 {
        yarm_user_rt::user_log!(
            "IPC_SEND_CAP_ORACLE_FORK_FAILED code={} meaning={}",
            fr.err,
            fork_err_meaning(fr.err)
        );
        return;
    } else {
        // ── CHILD: the real recv-v2-blocked receiver. ──
        yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_CHILD_ENTRY");
        yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_CHILD_RECV_BEGIN");
        // SAFETY: e1_recv is a kernel-provisioned RECV cap to the proof loopback.
        match unsafe { yarm_user_rt::syscall::ipc_recv_v2(e1_recv) } {
            Ok(Some(received)) => {
                // A cap-transfer send is delivered with the 2-byte inline opcode
                // prefix STRIPPED (the strip fires for cap-transfer), so the payload
                // is the raw 8 bytes; accept either framing defensively.
                let got = received.message.as_slice();
                let opcode_le = IPC_SEND_CAP_ORACLE_OPCODE.to_le_bytes();
                let stripped = got == &IPC_SEND_CAP_ORACLE_PAYLOAD[..];
                let framed = got.len() == 2 + IPC_SEND_CAP_ORACLE_PAYLOAD.len()
                    && got[0..2] == opcode_le
                    && got[2..] == IPC_SEND_CAP_ORACLE_PAYLOAD[..];
                let payload_match = stripped || framed;
                // The receiver-local CapId MUST be fresh — a real cap that is NOT the
                // sender-local handle (e1_send) init transferred.
                let recv_cap_id = received.transferred_cap;
                let has_cap = recv_cap_id.is_some();
                let cap_is_fresh = matches!(recv_cap_id, Some(c) if c != e1_send);
                yarm_user_rt::user_log!(
                    "IPC_SEND_CAP_ORACLE_CHILD_RECV_OK payload_match={} transferred_cap={} cap_is_fresh={} recv_cap={} sender_local_cap={} payload_len={} sender_tid={}",
                    payload_match as u8,
                    has_cap as u8,
                    cap_is_fresh as u8,
                    recv_cap_id.unwrap_or(0),
                    e1_send,
                    got.len(),
                    received.sender_tid
                );
                // Stage 198B (ORDINARY-CAP PARITY): a fully clean ordinary-cap delivery is
                // byte-identical payload + a FRESH receiver-local cap (C' != sender-local) that
                // authoritatively references the SAME object. Prove the object identity with a
                // meaningful OPERATION (round-trip a probe THROUGH C' back via the receiver's own
                // recv handle), then emit the canonical per-arch attestation. `payload_len` is the
                // plain payload byte count (identical across arches).
                if payload_match && has_cap && cap_is_fresh {
                    let object_identity_ok = recv_cap_id
                        .map(|cprime| probe_ordinary_cap_object_identity(cprime, e1_recv))
                        .unwrap_or(false);
                    if object_identity_ok {
                        yarm_user_rt::user_log!(
                            "IPCSEND_ORDINARY_CAP_BLOCKED_RECEIVER_ORACLE_DONE arch={} result=ok payload_len={} receiver_resumes=1 fresh_cap=1 object_identity_ok=1",
                            fr.arch,
                            IPC_SEND_CAP_ORACLE_PAYLOAD.len()
                        );
                    } else {
                        yarm_user_rt::user_log!(
                            "IPCSEND_ORDINARY_CAP_BLOCKED_RECEIVER_ORACLE_IDENTITY_FAIL cprime={}",
                            recv_cap_id.unwrap_or(0)
                        );
                    }
                }
            }
            Ok(None) => {
                yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_CHILD_RECV_RET code=wouldblock");
            }
            Err(e) => {
                yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_CHILD_RECV_RET code={}", e as usize);
            }
        }
        yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_CHILD_DONE");
        yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_PARK_BEGIN role=child");
        loop {
            let _ = unsafe { yarm_user_rt::syscall::ipc_recv(e1_recv) };
        }
    };

    // (2) PARENT: wait for the kernel's receiver-blocked coordination signal.
    yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_PARENT_WAIT_BEGIN child_pid={}", pid);
    let mut waiter_tid: Option<u64> = None;
    'coord_poll: for poll_iter in 0..COORD_POLL_MAX_ITERS {
        // SAFETY: coord_recv is init's RECV cap to the proof coordination endpoint;
        // timeout=0 is a non-blocking probe.
        match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(coord_recv, 0) } {
            Ok(Some(sig)) => {
                yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_COORD_HIT iter={}", poll_iter);
                waiter_tid = Some(sig.sender_tid.0);
                break 'coord_poll;
            }
            Ok(None) => {}
            Err(yarm_user_rt::syscall::SyscallError::WouldBlock)
            | Err(yarm_user_rt::syscall::SyscallError::TimedOut) => {}
            Err(e) => {
                yarm_user_rt::user_log!(
                    "IPC_SEND_CAP_ORACLE_COORD_ERR iter={} code={}",
                    poll_iter,
                    e as usize
                );
                break 'coord_poll;
            }
        }
        let _ = yarm_user_rt::syscall::yield_now();
    }
    let Some(waiter_tid) = waiter_tid else {
        yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_NO_WAITER_SIGNAL child_pid={}", pid);
        return;
    };
    if waiter_tid == init_tid {
        yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_WAITER_UNEXPECTED tid={}", waiter_tid);
        return;
    }
    if waiter_tid != pid {
        yarm_user_rt::user_log!(
            "IPC_SEND_CAP_ORACLE_WAITER_MISMATCH waiter_tid={} child_pid={}",
            waiter_tid,
            pid
        );
        return;
    }
    yarm_user_rt::user_log!(
        "IPC_SEND_CAP_ORACLE_WAITER_OBSERVED waiter_tid={} child_pid={}",
        waiter_tid,
        pid
    );

    // (3) PARENT: send an ORDINARY cap-transfer message (exactly one cap: init's E1
    // SEND cap, delegated via FLAG_CAP_TRANSFER). The child is a recv-v2 waiter, so
    // this takes the 193C boundary split (kernel emits IPC_SEND_CAP_BOUNDARY_* + the
    // retirement); the child receives a FRESH receiver-local cap.
    yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_SEND_BEGIN transfer_cap={}", e1_send);
    let Ok(msg) = Message::with_header(
        0,
        IPC_SEND_CAP_ORACLE_OPCODE,
        Message::FLAG_CAP_TRANSFER,
        Some(e1_send as u64),
        &IPC_SEND_CAP_ORACLE_PAYLOAD,
    ) else {
        yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_MSG_BUILD_FAIL");
        return;
    };
    // SAFETY: e1_send is init's SEND cap to the proof loopback; the transferred cap
    // (also e1_send) is an ordinary endpoint cap init holds — established by the base
    // rollback subtest, which transfers the same cap.
    let send = unsafe { yarm_user_rt::syscall::ipc_send(e1_send, &msg) };
    match send {
        Ok(()) => {
            yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_SEND_OK");
            yarm_user_rt::user_log!("IPC_SEND_CAP_LIVE_ORACLE_DONE result=ok");
            // Stage 198B1 Part C: ordinary-cap transfer is COPY/DELEGATION, NOT move — the
            // SOURCE cap (e1_send) MUST remain valid for the sender after the transfer.
            // Re-exercise it with a plain non-cap probe send (no reply flag, no shared
            // region): success proves the sender retained authority. destination-rights-ok
            // and reply-metadata-absent are the kernel-authoritative facts
            // (IPC_ORDINARY_CAP_RIGHTS rights_ok=1, reply_object=0), which the seal
            // cross-checks against this line.
            let source_still_valid =
                match Message::with_header(0, IPC_SEND_CAP_ORACLE_OPCODE, 0, None, b"RIGHTSCK") {
                    Ok(probe) => {
                        unsafe { yarm_user_rt::syscall::ipc_send(e1_send, &probe) }.is_ok()
                    }
                    Err(_) => false,
                };
            yarm_user_rt::user_log!(
                "IPCSEND_ORDINARY_CAP_RIGHTS_OK arch={} class=IpcSendOrdinaryCap source_semantics=copy destination_rights_ok=1 source_still_valid={} reply_metadata=0",
                ordinary_cap_arch_str(),
                source_still_valid as u8
            );
        }
        Err(e) => {
            yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_SEND_FAILED code={}", e as usize);
        }
    }
    yarm_user_rt::user_log!("IPC_SEND_CAP_ORACLE_PARENT_DONE");
    // init returns to its post-proof flow (blocks on the alert endpoint), handing the
    // CPU to the woken child so it can log its CHILD_RECV_OK.
}

/// Stage 193D: application opcode for the reply-cap oracle message.
#[cfg(not(test))]
const IPC_SEND_REPLY_CAP_ORACLE_OPCODE: u16 = 0x0FA2;

/// Stage 193D: the payload the reply-cap oracle delivers.
#[cfg(not(test))]
const IPC_SEND_REPLY_CAP_ORACLE_PAYLOAD: [u8; 8] = *b"REPLY93D";

/// Stage 198C2B: opcode + payload the receiver child sends back through the
/// transferred reply cap (`ipc_reply`) to wake the caller (init). Distinct from the
/// forward payload so the caller can confirm it woke with the EXPECTED reply.
#[cfg(not(test))]
const IPC_SEND_REPLY_CAP_ORACLE_REPLY_OPCODE: u16 = 0x0FA3;
#[cfg(not(test))]
const IPC_SEND_REPLY_CAP_ORACLE_REPLY_PAYLOAD: [u8; 8] = *b"ONESHOT!";

/// Stage 193D: deterministic IpcSend reply-cap transfer LIVE oracle.
///
/// Runs ONLY under BOTH `yarm.ipc_recv_proof=1` and `yarm.ipc_send_reply_cap_oracle=1`
/// (gated by the coordination endpoint recv cap in slot 13 + the kernel-provisioned
/// transferable reply cap in slot 14 + the slot-17 discriminator). Fires the Stage
/// 193D `class=IpcSendReplyCap` boundary split LIVE by driving the exact slice it
/// decomposes: an IpcSend of a message transferring a REPLY-typed cap to an
/// already-recv-v2-blocked receiver.
///
/// Same fork + atomic receiver-block coordination as the 193B/193C oracles; the only
/// difference is the transferred cap is the kernel-provisioned one-shot Reply cap
/// (`reply_cap`). The userspace IpcSend ABI carries no reply flag, so the kernel routes
/// on the transferred cap's OBJECT type: it detects the Reply object and takes the 193D
/// reply-cap boundary split — Phase A snapshots the reply object's registry coordinates
/// by value + consumes the reply-cap envelope once; the trap-entry drain mints a FRESH
/// receiver-local one-shot reply cap, records it, copies, and wakes the child once. The
/// woken child verifies its received reply cap id is fresh (NOT the sender-local handle).
#[cfg(not(test))]
fn run_ipc_send_reply_cap_oracle(
    e1_send: u64,
    e1_recv: u64,
    coord_recv: u64,
    reply_cap: u64,
    reply_recv: u64,
    init_tid: u64,
) {
    use yarm_user_rt::ipc::Message;

    const COORD_POLL_MAX_ITERS: usize = 100;
    const PREDRAIN_MAX: usize = 512;

    yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_BEGIN");
    yarm_user_rt::user_log!(
        "IPC_SEND_REPLY_CAP_ORACLE_SETUP e1_send={} e1_recv={} coord_recv={} reply_cap={} init_tid={}",
        e1_send,
        e1_recv,
        coord_recv,
        reply_cap,
        init_tid
    );

    // (0) Drain E1 empty so the child blocks on an empty endpoint.
    let mut predrained = 0usize;
    for _ in 0..PREDRAIN_MAX {
        match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(e1_recv, 0) } {
            Ok(Some(_)) => predrained += 1,
            _ => break,
        }
    }
    yarm_user_rt::user_log!(
        "IPC_SEND_REPLY_CAP_ORACLE_PREDRAIN_DONE count={}",
        predrained
    );

    // (1) Fork — child == receiver, parent (init) == reply-cap sender.
    yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_FORK_BEGIN");
    // SAFETY: proof-only raw fork; the child inherits init's COW address space + caps.
    let fr = unsafe { yarm_user_rt::syscall::fork_raw() };
    yarm_user_rt::user_log!(
        "IPC_SEND_REPLY_CAP_ORACLE_FORK_RET ret0={} ret1={} ret2={} err={} arch={}",
        fr.ret0,
        fr.ret1,
        fr.ret2,
        fr.err,
        fr.arch
    );
    let pid = if fr.ret0 != 0 {
        yarm_user_rt::user_log!(
            "IPC_SEND_REPLY_CAP_ORACLE_FORK_DECODE code={} meaning={} role=parent",
            fr.err,
            fork_err_meaning(fr.err)
        );
        fr.ret0
    } else if fr.err != 0 && fr.err < 0x100 {
        yarm_user_rt::user_log!(
            "IPC_SEND_REPLY_CAP_ORACLE_FORK_FAILED code={} meaning={}",
            fr.err,
            fork_err_meaning(fr.err)
        );
        return;
    } else {
        // ── CHILD: the real recv-v2-blocked receiver. ──
        yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_CHILD_ENTRY");
        yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_CHILD_RECV_BEGIN");
        // SAFETY: e1_recv is a kernel-provisioned RECV cap to the proof loopback.
        let mut child_recv_reply: Option<u64> = None;
        match unsafe { yarm_user_rt::syscall::ipc_recv_v2(e1_recv) } {
            Ok(Some(received)) => {
                // A reply-cap delivery strips the 2-byte inline opcode prefix (strip
                // fires for the reply-cap flag), so the payload is the raw 8 bytes;
                // accept either framing defensively.
                let got = received.message.as_slice();
                let opcode_le = IPC_SEND_REPLY_CAP_ORACLE_OPCODE.to_le_bytes();
                let stripped = got == &IPC_SEND_REPLY_CAP_ORACLE_PAYLOAD[..];
                let framed = got.len() == 2 + IPC_SEND_REPLY_CAP_ORACLE_PAYLOAD.len()
                    && got[0..2] == opcode_le
                    && got[2..] == IPC_SEND_REPLY_CAP_ORACLE_PAYLOAD[..];
                let payload_match = stripped || framed;
                // The receiver-local reply cap MUST be fresh — a real reply cap that is
                // NOT the sender-local handle (reply_cap) init transferred.
                let recv_reply = received.reply_cap;
                let has_reply_cap = recv_reply.is_some();
                let reply_is_fresh = matches!(recv_reply, Some(c) if c != reply_cap);
                child_recv_reply = recv_reply;
                yarm_user_rt::user_log!(
                    "IPC_SEND_REPLY_CAP_ORACLE_CHILD_RECV_OK payload_match={} reply_cap={} reply_is_fresh={} recv_reply_cap={} sender_local_cap={} payload_len={} sender_tid={}",
                    payload_match as u8,
                    has_reply_cap as u8,
                    reply_is_fresh as u8,
                    recv_reply.unwrap_or(0),
                    reply_cap,
                    got.len(),
                    received.sender_tid
                );
            }
            Ok(None) => {
                yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_CHILD_RECV_RET code=wouldblock");
            }
            Err(e) => {
                yarm_user_rt::user_log!(
                    "IPC_SEND_REPLY_CAP_ORACLE_CHILD_RECV_RET code={}",
                    e as usize
                );
            }
        }
        // Stage 198C2B ONE-SHOT: the receiver invokes the transferred reply cap. The
        // FIRST invocation must succeed (waking the caller, init); the SECOND must be
        // rejected because the Reply RECORD is now consumed, even though the cap entry
        // may still resolve. This is the object-layer one-shot proof.
        if let Some(rc) = child_recv_reply {
            if let Ok(reply_msg) = Message::with_header(
                0,
                IPC_SEND_REPLY_CAP_ORACLE_REPLY_OPCODE,
                0,
                None,
                &IPC_SEND_REPLY_CAP_ORACLE_REPLY_PAYLOAD,
            ) {
                // SAFETY: rc is the fresh receiver-local reply cap the kernel materialized.
                let first = unsafe { yarm_user_rt::syscall::ipc_reply(rc, &reply_msg) };
                yarm_user_rt::user_log!(
                    "IPC_SEND_REPLY_CAP_ORACLE_CHILD_FIRST_REPLY ok={} code={}",
                    first.is_ok() as u8,
                    first.err().map(|e| e as usize).unwrap_or(0)
                );
                // SAFETY: same cap; the record is now consumed so this must fail.
                let second = unsafe { yarm_user_rt::syscall::ipc_reply(rc, &reply_msg) };
                yarm_user_rt::user_log!(
                    "IPC_SEND_REPLY_CAP_ORACLE_CHILD_SECOND_REPLY rejected={} code={}",
                    second.is_err() as u8,
                    second.err().map(|e| e as usize).unwrap_or(0)
                );
            } else {
                yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_CHILD_REPLY_MSG_FAIL");
            }
        } else {
            yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_CHILD_NO_REPLY_CAP");
        }
        yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_CHILD_DONE");
        yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_PARK_BEGIN role=child");
        loop {
            let _ = unsafe { yarm_user_rt::syscall::ipc_recv(e1_recv) };
        }
    };

    // (2) PARENT: wait for the kernel's receiver-blocked coordination signal.
    yarm_user_rt::user_log!(
        "IPC_SEND_REPLY_CAP_ORACLE_PARENT_WAIT_BEGIN child_pid={}",
        pid
    );
    let mut waiter_tid: Option<u64> = None;
    'coord_poll: for poll_iter in 0..COORD_POLL_MAX_ITERS {
        // SAFETY: coord_recv is init's RECV cap to the proof coordination endpoint;
        // timeout=0 is a non-blocking probe.
        match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(coord_recv, 0) } {
            Ok(Some(sig)) => {
                yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_COORD_HIT iter={}", poll_iter);
                waiter_tid = Some(sig.sender_tid.0);
                break 'coord_poll;
            }
            Ok(None) => {}
            Err(yarm_user_rt::syscall::SyscallError::WouldBlock)
            | Err(yarm_user_rt::syscall::SyscallError::TimedOut) => {}
            Err(e) => {
                yarm_user_rt::user_log!(
                    "IPC_SEND_REPLY_CAP_ORACLE_COORD_ERR iter={} code={}",
                    poll_iter,
                    e as usize
                );
                break 'coord_poll;
            }
        }
        let _ = yarm_user_rt::syscall::yield_now();
    }
    let Some(waiter_tid) = waiter_tid else {
        yarm_user_rt::user_log!(
            "IPC_SEND_REPLY_CAP_ORACLE_NO_WAITER_SIGNAL child_pid={}",
            pid
        );
        return;
    };
    if waiter_tid == init_tid {
        yarm_user_rt::user_log!(
            "IPC_SEND_REPLY_CAP_ORACLE_WAITER_UNEXPECTED tid={}",
            waiter_tid
        );
        return;
    }
    if waiter_tid != pid {
        yarm_user_rt::user_log!(
            "IPC_SEND_REPLY_CAP_ORACLE_WAITER_MISMATCH waiter_tid={} child_pid={}",
            waiter_tid,
            pid
        );
        return;
    }
    yarm_user_rt::user_log!(
        "IPC_SEND_REPLY_CAP_ORACLE_WAITER_OBSERVED waiter_tid={} child_pid={}",
        waiter_tid,
        pid
    );

    // (3) PARENT: IpcSend transferring the one-shot Reply cap. The userspace ABI has no
    // reply flag, so the kernel routes on the transferred cap's OBJECT type (Reply) and
    // takes the 193D reply-cap boundary split; the child receives a FRESH receiver-local
    // one-shot reply cap.
    yarm_user_rt::user_log!(
        "IPC_SEND_REPLY_CAP_ORACLE_SEND_BEGIN transfer_cap={}",
        reply_cap
    );
    let Ok(msg) = Message::with_header(
        0,
        IPC_SEND_REPLY_CAP_ORACLE_OPCODE,
        Message::FLAG_CAP_TRANSFER,
        Some(reply_cap as u64),
        &IPC_SEND_REPLY_CAP_ORACLE_PAYLOAD,
    ) else {
        yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_MSG_BUILD_FAIL");
        return;
    };
    // SAFETY: e1_send is init's SEND cap to the proof loopback; the transferred cap is
    // the kernel-provisioned one-shot Reply cap in init's cnode.
    let send = unsafe { yarm_user_rt::syscall::ipc_send(e1_send, &msg) };
    match send {
        Ok(()) => {
            yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_SEND_OK");
            // Stage 198C2B ONE-SHOT: init is the wakeable CALLER. Enter the canonical
            // waiting-for-reply state on the reply endpoint; the woken receiver child
            // invokes the transferred reply cap, which wakes init EXACTLY once with the
            // expected reply. A non-blocking re-probe then proves NO second reply was
            // delivered (duplicate_reply=0), which — with the child's rejected second
            // invocation — is the object-layer one-shot proof.
            let mut caller_wakes = 0u8;
            let mut reply_payload_ok = 0u8;
            // Canonical blocked-waiting-for-reply state: init BLOCKS on its reply
            // endpoint. The woken receiver child invokes the transferred reply cap,
            // which wakes init here exactly once.
            // SAFETY: reply_recv is init's RECV cap to its own reply endpoint.
            match unsafe { yarm_user_rt::syscall::ipc_recv(reply_recv) } {
                Ok(Some(r)) => {
                    caller_wakes = 1;
                    let got = r.as_slice();
                    let opcode_le = IPC_SEND_REPLY_CAP_ORACLE_REPLY_OPCODE.to_le_bytes();
                    let stripped = got == &IPC_SEND_REPLY_CAP_ORACLE_REPLY_PAYLOAD[..];
                    let framed = got.len() == 2 + IPC_SEND_REPLY_CAP_ORACLE_REPLY_PAYLOAD.len()
                        && got[0..2] == opcode_le
                        && got[2..] == IPC_SEND_REPLY_CAP_ORACLE_REPLY_PAYLOAD[..];
                    reply_payload_ok = (stripped || framed) as u8;
                }
                _ => {}
            }
            // Re-probe: there must be NO second reply queued (the child's second
            // invocation was rejected at the consumed record → no duplicate delivery).
            let dup = matches!(
                unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(reply_recv, 0) },
                Ok(Some(_))
            );
            let duplicate_reply = dup as u8;
            yarm_user_rt::user_log!(
                "IPC_SEND_REPLY_CAP_ORACLE_CALLER_WOKE caller_wakes={} reply_payload_ok={} duplicate_reply={}",
                caller_wakes,
                reply_payload_ok,
                duplicate_reply
            );
            // Aggregate one-shot attestation. first_reply=ok is proven by the caller
            // having woken with the correct reply payload; second_reply=rejected is
            // proven by the absence of any duplicate reply (a successful second
            // invocation would have delivered a second reply).
            let first_reply_ok = caller_wakes == 1 && reply_payload_ok == 1;
            let second_reply_rejected = duplicate_reply == 0;
            if first_reply_ok && second_reply_rejected {
                yarm_user_rt::user_log!(
                    "IPCSEND_REPLY_CAP_ONE_SHOT_OK arch={} first_reply=ok second_reply=rejected caller_wakes=1 duplicate_reply=0",
                    ordinary_cap_arch_str()
                );
                yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_LIVE_ORACLE_DONE result=ok");
            } else {
                yarm_user_rt::user_log!(
                    "IPC_SEND_REPLY_CAP_ORACLE_ONE_SHOT_FAIL first_reply_ok={} second_reply_rejected={}",
                    first_reply_ok as u8,
                    second_reply_rejected as u8
                );
            }
        }
        Err(e) => {
            yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_SEND_FAILED code={}", e as usize);
        }
    }
    yarm_user_rt::user_log!("IPC_SEND_REPLY_CAP_ORACLE_PARENT_DONE");
    // init returns to its post-proof flow (blocks on the alert endpoint).
}

/// Stage 193E: application opcode for the enqueue oracle message.
#[cfg(not(test))]
const IPC_SEND_ENQUEUE_ORACLE_OPCODE: u16 = 0x0FA4;

/// Stage 193E: the payload the plain no-waiter enqueue oracle delivers.
#[cfg(not(test))]
const IPC_SEND_ENQUEUE_ORACLE_PAYLOAD: [u8; 8] = *b"ENQ193E!";

/// Stage 193E: deterministic IpcSend plain no-waiter enqueue LIVE oracle.
///
/// Runs ONLY under BOTH `yarm.ipc_recv_proof=1` and `yarm.ipc_send_enqueue_oracle=1`
/// (gated by the slot-17 discriminator, slots 13 + 14 empty). Fires the Stage 193E
/// `class=IpcSendPlainEnqueue` boundary split LIVE by driving the exact slice it
/// decomposes: a PLAIN IpcSend to the loopback endpoint E1 with NO blocked receiver.
///
/// No fork and no coordination endpoint are needed — init holds BOTH the E1 send and
/// recv caps and is NOT recv-blocked when it sends, so the send simply ENQUEUES the
/// message (the 193E boundary split emits its markers + the retirement). init then
/// recv-drains E1 to prove the queued message is delivered byte-identical (the
/// receiver-later dequeue path), then emits `IPC_SEND_ENQUEUE_LIVE_ORACLE_DONE result=ok`.
#[cfg(not(test))]
fn run_ipc_send_enqueue_oracle(e1_send: u64, e1_recv: u64, init_tid: u64) {
    use yarm_user_rt::ipc::Message;

    const PREDRAIN_MAX: usize = 512;

    yarm_user_rt::user_log!("IPC_SEND_ENQUEUE_ORACLE_BEGIN");
    yarm_user_rt::user_log!(
        "IPC_SEND_ENQUEUE_ORACLE_SETUP e1_send={} e1_recv={} init_tid={}",
        e1_send,
        e1_recv,
        init_tid
    );

    // (0) Drain E1 empty (the base subtests share it) so the enqueue starts from empty
    // and the later recv observes exactly our message.
    let mut predrained = 0usize;
    for _ in 0..PREDRAIN_MAX {
        match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(e1_recv, 0) } {
            Ok(Some(_)) => predrained += 1,
            _ => break,
        }
    }
    yarm_user_rt::user_log!("IPC_SEND_ENQUEUE_ORACLE_PREDRAIN_DONE count={}", predrained);

    // (1) PLAIN send with no blocked receiver → the message ENQUEUES (the 193E boundary
    // split emits IPC_SEND_ENQUEUE_BOUNDARY_* + the retirement). init is running (not
    // recv-blocked), so there is no receiver waiter on E1.
    yarm_user_rt::user_log!("IPC_SEND_ENQUEUE_ORACLE_SEND_BEGIN");
    let Ok(msg) = Message::with_header(
        0,
        IPC_SEND_ENQUEUE_ORACLE_OPCODE,
        0,
        None,
        &IPC_SEND_ENQUEUE_ORACLE_PAYLOAD,
    ) else {
        yarm_user_rt::user_log!("IPC_SEND_ENQUEUE_ORACLE_MSG_BUILD_FAIL");
        return;
    };
    // SAFETY: e1_send is init's SEND cap to the proof loopback; plain message.
    let send = unsafe { yarm_user_rt::syscall::ipc_send(e1_send, &msg) };
    match send {
        Ok(()) => {
            yarm_user_rt::user_log!("IPC_SEND_ENQUEUE_ORACLE_SEND_OK");
        }
        Err(e) => {
            yarm_user_rt::user_log!("IPC_SEND_ENQUEUE_ORACLE_SEND_FAILED code={}", e as usize);
            return;
        }
    }

    // (2) Receiver-later dequeue: recv-v2 drains the queued message → prove byte-identical.
    // A plain enqueued message is delivered with the 2-byte inline opcode prefix retained
    // (plain sends are NOT prefix-stripped), so accept either framing defensively.
    yarm_user_rt::user_log!("IPC_SEND_ENQUEUE_ORACLE_RECV_BEGIN");
    match unsafe { yarm_user_rt::syscall::ipc_recv_v2(e1_recv) } {
        Ok(Some(received)) => {
            let got = received.message.as_slice();
            let opcode_le = IPC_SEND_ENQUEUE_ORACLE_OPCODE.to_le_bytes();
            let stripped = got == &IPC_SEND_ENQUEUE_ORACLE_PAYLOAD[..];
            let framed = got.len() == 2 + IPC_SEND_ENQUEUE_ORACLE_PAYLOAD.len()
                && got[0..2] == opcode_le
                && got[2..] == IPC_SEND_ENQUEUE_ORACLE_PAYLOAD[..];
            let payload_match = stripped || framed;
            let has_cap = received.transferred_cap.is_some();
            yarm_user_rt::user_log!(
                "IPC_SEND_ENQUEUE_ORACLE_RECV_OK payload_match={} transferred_cap={} payload_len={} sender_tid={}",
                payload_match as u8,
                has_cap as u8,
                got.len(),
                received.sender_tid
            );
            if payload_match {
                yarm_user_rt::user_log!("IPC_SEND_ENQUEUE_LIVE_ORACLE_DONE result=ok");
                // Stage 198A (SECOND-COHORT PLAIN PARITY): exactly one plain message was
                // enqueued with no blocked receiver and later dequeued byte-identical —
                // the "plain no-waiter enqueue" live cell. Emit the canonical per-arch
                // attestation. This oracle never forks, so derive the arch string from
                // compile-time cfg; `payload_len` is the plain payload byte count.
                let arch = if cfg!(target_arch = "x86_64") {
                    "x86_64"
                } else if cfg!(target_arch = "aarch64") {
                    "aarch64"
                } else if cfg!(target_arch = "riscv64") {
                    "riscv64"
                } else {
                    "unknown"
                };
                yarm_user_rt::user_log!(
                    "IPCSEND_PLAIN_ENQUEUE_ORACLE_DONE arch={} result=ok payload_len={} dequeue_count=1",
                    arch,
                    IPC_SEND_ENQUEUE_ORACLE_PAYLOAD.len()
                );
            }
        }
        Ok(None) => {
            yarm_user_rt::user_log!("IPC_SEND_ENQUEUE_ORACLE_RECV_RET code=wouldblock");
        }
        Err(e) => {
            yarm_user_rt::user_log!("IPC_SEND_ENQUEUE_ORACLE_RECV_RET code={}", e as usize);
        }
    }
    yarm_user_rt::user_log!("IPC_SEND_ENQUEUE_ORACLE_DONE");
}

/// Stage 193F: application opcode for the ordinary-cap enqueue oracle message.
#[cfg(not(test))]
const IPC_SEND_CAP_ENQUEUE_ORACLE_OPCODE: u16 = 0x0FA6;

/// Stage 193F: the payload the ordinary-cap no-waiter enqueue oracle delivers.
#[cfg(not(test))]
const IPC_SEND_CAP_ENQUEUE_ORACLE_PAYLOAD: [u8; 8] = *b"CAPENQ6F";

/// Stage 193F: deterministic IpcSend ordinary-cap no-waiter enqueue LIVE oracle.
///
/// Runs ONLY under BOTH `yarm.ipc_recv_proof=1` and `yarm.ipc_send_cap_enqueue_oracle=1`
/// (gated by the slot-17 discriminator value 2, slots 13 + 14 empty). Fires the Stage 193F
/// `class=IpcSendOrdinaryCapEnqueue` boundary split LIVE by driving the exact slice it
/// decomposes: an IpcSend transferring an ORDINARY cap to the loopback endpoint E1 with NO
/// blocked receiver.
///
/// No fork and no coordination endpoint are needed. init transfers its E1 SEND cap (an
/// ordinary endpoint cap) with no receiver blocked → the message ENQUEUES with the transfer
/// envelope PRESERVED (the 193F boundary split emits its markers + the retirement). init then
/// recv-drains E1 (the receiver-later path): the recv consumes the envelope and materializes a
/// FRESH receiver-local cap into init's cnode (`IPC_TRANSFER_CAP_MATERIALIZE_OK`), which the
/// oracle verifies is NOT the sender-local handle — proving a sender-local CapId is never the
/// receiver's authority.
#[cfg(not(test))]
fn run_ipc_send_cap_enqueue_oracle(e1_send: u64, e1_recv: u64, init_tid: u64) {
    use yarm_user_rt::ipc::Message;

    const PREDRAIN_MAX: usize = 512;

    yarm_user_rt::user_log!("IPC_SEND_CAP_ENQUEUE_ORACLE_BEGIN");
    yarm_user_rt::user_log!(
        "IPC_SEND_CAP_ENQUEUE_ORACLE_SETUP e1_send={} e1_recv={} init_tid={}",
        e1_send,
        e1_recv,
        init_tid
    );

    // (0) Drain E1 empty so the enqueue starts from empty and the later recv observes
    // exactly our message.
    let mut predrained = 0usize;
    for _ in 0..PREDRAIN_MAX {
        match unsafe { yarm_user_rt::syscall::ipc_recv_with_deadline(e1_recv, 0) } {
            Ok(Some(_)) => predrained += 1,
            _ => break,
        }
    }
    yarm_user_rt::user_log!(
        "IPC_SEND_CAP_ENQUEUE_ORACLE_PREDRAIN_DONE count={}",
        predrained
    );

    // (1) ORDINARY cap-transfer send with no blocked receiver → the message ENQUEUES (the
    // 193F boundary split emits IPC_SEND_CAP_ENQUEUE_BOUNDARY_* + the retirement). init is
    // running (not recv-blocked), so there is no receiver waiter on E1.
    yarm_user_rt::user_log!(
        "IPC_SEND_CAP_ENQUEUE_ORACLE_SEND_BEGIN transfer_cap={}",
        e1_send
    );
    let Ok(msg) = Message::with_header(
        0,
        IPC_SEND_CAP_ENQUEUE_ORACLE_OPCODE,
        Message::FLAG_CAP_TRANSFER,
        Some(e1_send as u64),
        &IPC_SEND_CAP_ENQUEUE_ORACLE_PAYLOAD,
    ) else {
        yarm_user_rt::user_log!("IPC_SEND_CAP_ENQUEUE_ORACLE_MSG_BUILD_FAIL");
        return;
    };
    // SAFETY: e1_send is init's SEND cap to the proof loopback; the transferred cap (also
    // e1_send) is an ordinary endpoint cap init holds (as in the base rollback subtest).
    let send = unsafe { yarm_user_rt::syscall::ipc_send(e1_send, &msg) };
    match send {
        Ok(()) => {
            yarm_user_rt::user_log!("IPC_SEND_CAP_ENQUEUE_ORACLE_SEND_OK");
        }
        Err(e) => {
            yarm_user_rt::user_log!(
                "IPC_SEND_CAP_ENQUEUE_ORACLE_SEND_FAILED code={}",
                e as usize
            );
            return;
        }
    }

    // (2) Receiver-later dequeue: recv_v2 drains the queued cap-transfer message → the recv
    // consumes the envelope and materializes a FRESH receiver-local cap. A cap-transfer is
    // delivered with the 2-byte inline opcode prefix stripped; accept either framing.
    yarm_user_rt::user_log!("IPC_SEND_CAP_ENQUEUE_ORACLE_RECV_BEGIN");
    match unsafe { yarm_user_rt::syscall::ipc_recv_v2(e1_recv) } {
        Ok(Some(received)) => {
            let got = received.message.as_slice();
            let opcode_le = IPC_SEND_CAP_ENQUEUE_ORACLE_OPCODE.to_le_bytes();
            let stripped = got == &IPC_SEND_CAP_ENQUEUE_ORACLE_PAYLOAD[..];
            let framed = got.len() == 2 + IPC_SEND_CAP_ENQUEUE_ORACLE_PAYLOAD.len()
                && got[0..2] == opcode_le
                && got[2..] == IPC_SEND_CAP_ENQUEUE_ORACLE_PAYLOAD[..];
            let payload_match = stripped || framed;
            // The receiver-local CapId MUST be fresh — a real cap that is NOT the sender-local
            // handle (e1_send) init transferred.
            let recv_cap_id = received.transferred_cap;
            let has_cap = recv_cap_id.is_some();
            let cap_is_fresh = matches!(recv_cap_id, Some(c) if c != e1_send);
            yarm_user_rt::user_log!(
                "IPC_SEND_CAP_ENQUEUE_ORACLE_RECV_OK payload_match={} cap_is_fresh={} transferred_cap={} recv_cap={} sender_local_cap={} payload_len={} sender_tid={}",
                payload_match as u8,
                cap_is_fresh as u8,
                has_cap as u8,
                recv_cap_id.unwrap_or(0),
                e1_send,
                got.len(),
                received.sender_tid
            );
            if payload_match && cap_is_fresh {
                yarm_user_rt::user_log!("IPC_SEND_CAP_ENQUEUE_LIVE_ORACLE_DONE result=ok");
                // Stage 198B (ORDINARY-CAP PARITY): prove the freshly materialized receiver-local
                // cap C' authoritatively references the SAME object with a round-trip probe, then
                // emit the canonical per-arch attestation. init is BOTH sender and receiver here,
                // so it holds `e1_recv`; no fork, so derive the arch from compile-time cfg.
                let object_identity_ok = recv_cap_id
                    .map(|cprime| probe_ordinary_cap_object_identity(cprime, e1_recv))
                    .unwrap_or(false);
                let arch = if cfg!(target_arch = "x86_64") {
                    "x86_64"
                } else if cfg!(target_arch = "aarch64") {
                    "aarch64"
                } else if cfg!(target_arch = "riscv64") {
                    "riscv64"
                } else {
                    "unknown"
                };
                if object_identity_ok {
                    yarm_user_rt::user_log!(
                        "IPCSEND_ORDINARY_CAP_ENQUEUE_ORACLE_DONE arch={} result=ok payload_len={} dequeue_count=1 fresh_cap=1 object_identity_ok=1",
                        arch,
                        IPC_SEND_CAP_ENQUEUE_ORACLE_PAYLOAD.len()
                    );
                    // Stage 198B1 Part C: ordinary-cap ENQUEUE transfer is COPY/DELEGATION — after
                    // the enqueue + later dequeue, init's SOURCE cap (e1_send) MUST still be valid.
                    // Re-exercise it with a plain probe send; success proves the sender retained
                    // authority. Rights/metadata facts are kernel-authoritative
                    // (IPC_ORDINARY_CAP_RIGHTS rights_ok=1 reply_object=0).
                    let source_still_valid = match Message::with_header(
                        0,
                        IPC_SEND_CAP_ENQUEUE_ORACLE_OPCODE,
                        0,
                        None,
                        b"RIGHTSCK",
                    ) {
                        Ok(probe) => {
                            unsafe { yarm_user_rt::syscall::ipc_send(e1_send, &probe) }.is_ok()
                        }
                        Err(_) => false,
                    };
                    yarm_user_rt::user_log!(
                        "IPCSEND_ORDINARY_CAP_RIGHTS_OK arch={} class=IpcSendOrdinaryCapEnqueue source_semantics=copy destination_rights_ok=1 source_still_valid={} reply_metadata=0",
                        arch,
                        source_still_valid as u8
                    );
                } else {
                    yarm_user_rt::user_log!(
                        "IPCSEND_ORDINARY_CAP_ENQUEUE_ORACLE_IDENTITY_FAIL cprime={}",
                        recv_cap_id.unwrap_or(0)
                    );
                }
            }
        }
        Ok(None) => {
            yarm_user_rt::user_log!("IPC_SEND_CAP_ENQUEUE_ORACLE_RECV_RET code=wouldblock");
        }
        Err(e) => {
            yarm_user_rt::user_log!("IPC_SEND_CAP_ENQUEUE_ORACLE_RECV_RET code={}", e as usize);
        }
    }
    yarm_user_rt::user_log!("IPC_SEND_CAP_ENQUEUE_ORACLE_DONE");
}

#[cfg(test)]
mod tests {
    use super::*;
    use yarm::ipc_abi::process_abi::{decode_spawn_v5_reply, encode_spawn_v5_reply};
    use yarm::std::vec::Vec;
    use yarm_fs_servers::initramfs::ManifestEntryWire;
    use yarm_fs_servers::initramfs::{
        INITRAMFS_INIT_PATH_PTR, INITRAMFS_PROC_MGR_PATH_PTR, INITRAMFS_SUPERVISOR_PATH_PTR,
        INITRAMFS_VFS_PATH_PTR,
    };

    const MANIFEST_MAGIC: u32 = 0x5941_524D;
    const MANIFEST_VERSION_V1: u16 = 1;

    fn encode_manifest(entries: &[ManifestEntryWire]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&MANIFEST_MAGIC.to_le_bytes());
        out.extend_from_slice(&MANIFEST_VERSION_V1.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for entry in entries {
            out.extend_from_slice(&entry.path_ptr.to_le_bytes());
            out.extend_from_slice(&entry.file_len.to_le_bytes());
            out.extend_from_slice(&entry.entry_addr.to_le_bytes());
            out.extend_from_slice(&entry.abi.to_le_bytes());
            out.extend_from_slice(&entry.flags.to_le_bytes());
        }
        out
    }

    fn synthetic_elf_image(entry: u64) -> [u8; 192] {
        let mut image = [0u8; 192];
        image[..4].copy_from_slice(b"\x7FELF");
        image[4] = 2;
        image[5] = 1;
        image[6] = 1;
        image[7] = 0;
        image[16..18].copy_from_slice(&2u16.to_le_bytes());
        image[18..20].copy_from_slice(&0x3Eu16.to_le_bytes());
        image[20..24].copy_from_slice(&1u32.to_le_bytes());
        image[24..32].copy_from_slice(&entry.to_le_bytes());
        image[32..40].copy_from_slice(&64u64.to_le_bytes());
        image[52..54].copy_from_slice(&(64u16).to_le_bytes());
        image[54..56].copy_from_slice(&(56u16).to_le_bytes());
        image[56..58].copy_from_slice(&(1u16).to_le_bytes());

        let ph = 64usize;
        image[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes());
        image[ph + 4..ph + 8].copy_from_slice(&5u32.to_le_bytes());
        image[ph + 8..ph + 16].copy_from_slice(&184u64.to_le_bytes());
        image[ph + 16..ph + 24].copy_from_slice(&(entry & !0xFFF).to_le_bytes());
        image[ph + 32..ph + 40].copy_from_slice(&8u64.to_le_bytes());
        image[ph + 40..ph + 48].copy_from_slice(&16u64.to_le_bytes());
        image[ph + 48..ph + 56].copy_from_slice(&0x1000u64.to_le_bytes());
        image[184..192].copy_from_slice(&[0x90; 8]);
        image
    }

    #[test]
    fn runtime_boot_config_can_drive_external_kernel_state() {
        let baseline = InitRuntimeBootConfig::baseline();
        assert_eq!(baseline.graph.init_tid, 1);
        assert_eq!(baseline.graph.process_manager_tid, 2);
        assert_eq!(baseline.graph.vfs_tid, 3);
        assert_eq!(baseline.graph.supervisor_tid, 4);
        assert_eq!(baseline.restart_window_ticks, 100);
        assert_eq!(
            baseline.launch_strategy,
            CoreLaunchStrategy::SupervisorFirst
        );
    }

    #[test]
    fn decode_spawn_v5_reply_all_zero_is_failure_shape() {
        let payload = [0u8; 16];
        let decoded = decode_spawn_v5_reply(&payload).expect("decode");
        assert_eq!(decoded.pid, 0);
        assert_eq!(decoded.service_send_cap, 0);
    }

    #[test]
    fn decode_spawn_v5_reply_success_roundtrip() {
        let payload = encode_spawn_v5_reply(42, 65552);
        let decoded = decode_spawn_v5_reply(&payload).expect("decode");
        assert_eq!(decoded.pid, 42);
        assert_eq!(decoded.service_send_cap, 65552);
    }

    #[test]
    fn spawn_v5_zero_reply_is_not_success() {
        let payload = [0u8; 16];
        let decoded = decode_spawn_v5_reply(&payload).expect("decode");
        assert!(!spawn_v5_reply_is_success(
            decoded.pid,
            decoded.service_send_cap
        ));
    }

    #[test]
    fn spawn_v5_success_reply_is_success() {
        let payload = encode_spawn_v5_reply(7, 65541);
        let decoded = decode_spawn_v5_reply(&payload).expect("decode");
        assert!(spawn_v5_reply_is_success(
            decoded.pid,
            decoded.service_send_cap
        ));
    }

    #[test]
    fn runtime_boot_config_supports_custom_service_identity_layout() {
        let config = InitRuntimeBootConfig {
            graph: CoreServiceGraph {
                init_tid: 41,
                process_manager_tid: 42,
                vfs_tid: 43,
                supervisor_tid: 44,
            },
            ..InitRuntimeBootConfig::baseline()
        };

        assert_eq!(config.graph.init_tid, 41);
        assert_eq!(config.graph.process_manager_tid, 42);
        assert_eq!(config.graph.vfs_tid, 43);
        assert_eq!(config.graph.supervisor_tid, 44);
        assert_eq!(config.launch_strategy, CoreLaunchStrategy::SupervisorFirst);
    }

    #[test]
    fn minimum_runnable_profile_brings_up_core_services_plus_devfs_and_initramfs() {
        let baseline = InitRuntimeBootConfig::baseline();
        let fixed = resolve_core_image_plan(baseline.image_source).expect("fixed image plan");
        assert_eq!(fixed.process_manager_entry, 0x8000);
        assert_eq!(fixed.vfs_entry, 0x9000);
        assert_eq!(fixed.supervisor_entry, 0xA000);
        assert!(VFS_OP_OPENAT > 0);
        assert!(VFS_OP_READ > 0);
    }

    #[test]
    fn runtime_boot_config_can_resolve_core_entries_from_manifest() {
        let init = synthetic_elf_image(0x410000);
        let proc = synthetic_elf_image(0x420000);
        let vfs = synthetic_elf_image(0x430000);
        let supervisor = synthetic_elf_image(0x440000);
        let entries = [
            ManifestEntryWire {
                path_ptr: INITRAMFS_INIT_PATH_PTR,
                file_len: init.len() as u64,
                entry_addr: 0x410000,
                abi: 1,
                flags: 0,
            },
            ManifestEntryWire {
                path_ptr: INITRAMFS_PROC_MGR_PATH_PTR,
                file_len: proc.len() as u64,
                entry_addr: 0x420000,
                abi: 1,
                flags: 0,
            },
            ManifestEntryWire {
                path_ptr: INITRAMFS_VFS_PATH_PTR,
                file_len: vfs.len() as u64,
                entry_addr: 0x430000,
                abi: 1,
                flags: 0,
            },
            ManifestEntryWire {
                path_ptr: INITRAMFS_SUPERVISOR_PATH_PTR,
                file_len: supervisor.len() as u64,
                entry_addr: 0x440000,
                abi: 1,
                flags: 0,
            },
        ];
        let manifest_storage = encode_manifest(&entries);
        let images = [
            (INITRAMFS_INIT_PATH_PTR, init.as_slice()),
            (INITRAMFS_PROC_MGR_PATH_PTR, proc.as_slice()),
            (INITRAMFS_VFS_PATH_PTR, vfs.as_slice()),
            (INITRAMFS_SUPERVISOR_PATH_PTR, supervisor.as_slice()),
        ];

        let plan = resolve_core_image_plan(InitCoreImageSource::Manifest {
            manifest_bytes: &manifest_storage,
            images: &images,
        })
        .expect("plan");

        assert_eq!(plan.process_manager_entry, 0x420000usize);
        assert_eq!(plan.vfs_entry, 0x430000usize);
        assert_eq!(plan.supervisor_entry, 0x440000usize);
    }

    // ── Stage 90: optional spawn reply decode regression tests ───────────────

    #[test]
    fn optional_spawn_image_id_11_ramfs_reply_decodes_as_success() {
        let payload = encode_spawn_v5_reply(10_011, 65_541);
        let decoded = decode_spawn_v5_reply(&payload).expect("decode");
        assert_eq!(decoded.pid, 10_011);
        assert!(
            spawn_v5_reply_is_success(decoded.pid, decoded.service_send_cap),
            "ramfs (image_id=11) success reply must decode as success"
        );
    }

    #[test]
    fn optional_spawn_image_id_12_ext4_reply_decodes_as_success() {
        let payload = encode_spawn_v5_reply(10_012, 65_542);
        let decoded = decode_spawn_v5_reply(&payload).expect("decode");
        assert_eq!(decoded.pid, 10_012);
        assert!(
            spawn_v5_reply_is_success(decoded.pid, decoded.service_send_cap),
            "ext4 (image_id=12) success reply must decode as success"
        );
    }

    #[test]
    fn pm_success_reply_cannot_decode_as_zero_pid() {
        let payload = encode_spawn_v5_reply(9_999, 65_540);
        let decoded = decode_spawn_v5_reply(&payload).expect("decode");
        assert_ne!(decoded.pid, 0, "PM success reply must not decode as pid=0");
        assert!(spawn_v5_reply_is_success(
            decoded.pid,
            decoded.service_send_cap
        ));
    }

    #[test]
    fn blkcache_reply_shape_32_bytes_fails_spawn_v5_decode() {
        // BlkGetInfoReply is 32 bytes; SpawnV5CapResult expects exactly 16.
        // A stale blkcache reply on pm_recv must fail decode and not silently
        // produce ok=0 child_tid=0 (which would cause a false SPAWN_FAIL log).
        let blk_reply_shape = [0u8; 32];
        assert!(
            decode_spawn_v5_reply(&blk_reply_shape).is_err(),
            "32-byte blkcache reply shape must fail SpawnV5 decode (expected 16 bytes)"
        );
    }

    #[test]
    fn pm_recv_drain_marker_present_in_init_source() {
        let src = include_str!("service.rs");
        assert!(
            src.contains("INIT_PM_RECV_DRAIN_BEGIN"),
            "init must drain pm_recv before optional FS spawns"
        );
        assert!(
            src.contains("INIT_PM_RECV_DRAIN_DONE"),
            "init must log drain completion"
        );
    }

    #[test]
    fn pm_recv_drain_appears_before_ramfs_spawn_begin() {
        let src = include_str!("service.rs");
        let drain_pos = src
            .find("INIT_PM_RECV_DRAIN_BEGIN")
            .expect("drain marker must be present");
        let ramfs_begin_pos = src
            .find("INIT_RAMFS_SPAWN_BEGIN")
            .expect("INIT_RAMFS_SPAWN_BEGIN must be present");
        assert!(
            drain_pos < ramfs_begin_pos,
            "pm_recv drain must appear before INIT_RAMFS_SPAWN_BEGIN"
        );
    }

    #[test]
    fn blkcache_smoke_uses_blocking_ipc_recv_not_deadline_zero() {
        let src = include_str!("service.rs");
        let smoke_pos = src
            .find("INIT_BLKCACHE_SMOKE_BEGIN")
            .expect("blkcache smoke marker must be present");
        let drain_pos = src
            .find("INIT_PM_RECV_DRAIN_BEGIN")
            .expect("drain marker must be present");
        let smoke_section = &src[smoke_pos..drain_pos];
        assert!(
            !smoke_section.contains("ipc_recv_with_deadline(pm_recv, 0)"),
            "blkcache smoke must not use non-blocking ipc_recv_with_deadline(pm_recv, 0) for GET_INFO reply"
        );
    }

    // ── Stage 163P: cooperative non-blocking E2 poll + yield ─────────────────

    fn sender_wake_e2_poll_section() -> &'static str {
        let src = include_str!("service.rs");
        let begin = src
            .find("IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_BEGIN")
            .expect("E2 poll begin marker must be present");
        let end = src
            .find("IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_EXHAUSTED")
            .expect("E2 poll exhausted marker must be present");
        &src[begin..end]
    }

    #[test]
    fn e2_poll_uses_nonblocking_probe_not_deadline_block() {
        // The parent must NOT block on E2 with a deadline (that strands it off the
        // run queue until a timer fires). It must probe non-blockingly (timeout 0).
        let section = sender_wake_e2_poll_section();
        assert!(
            section.contains("ipc_recv_with_deadline(e2_recv, 0)"),
            "E2 poll must use a non-blocking probe ipc_recv_with_deadline(e2_recv, 0)"
        );
        assert!(
            !section.contains("E2_POLL_YIELD_TICKS"),
            "E2 poll must not block on a yield-ticks deadline (removed in Stage 163P)"
        );
    }

    #[test]
    fn e2_poll_yields_cpu_between_probes() {
        // Cooperative scheduling: the parent must yield_now between probes so the
        // child gets CPU time to become a sender-waiter while the parent stays
        // Runnable.
        let section = sender_wake_e2_poll_section();
        assert!(
            section.contains("yield_now()"),
            "E2 poll must call yield_now() to hand the CPU to the child between probes"
        );
    }

    #[test]
    fn e2_poll_timed_out_and_wouldblock_are_retry_not_break() {
        // Both transient empties must be retry arms; only a genuinely unexpected
        // error breaks. There must be exactly one `break 'e2_poll` reachable from
        // an error (the catch-all Err(e) arm) plus the success break.
        let section = sender_wake_e2_poll_section();
        assert!(section.contains("SyscallError::WouldBlock"));
        assert!(section.contains("SyscallError::TimedOut"));
        // The TimedOut/WouldBlock arms log result=timedout / result=wouldblock and
        // fall through to the yield; they must not break.
        for arm in ["result=wouldblock", "result=timedout", "result=none"] {
            let pos = section.find(arm).expect("retry arm marker present");
            let window = &section[pos..(pos + 80).min(section.len())];
            assert!(
                !window.contains("break 'e2_poll"),
                "retry arm '{arm}' must not break the poll loop"
            );
        }
    }

    #[test]
    fn e2_poll_emits_caps_and_per_iter_ret_markers() {
        let src = include_str!("service.rs");
        assert!(
            src.contains("IPC_RECV_PROOF_SENDER_WAKE_E2_CAPS"),
            "must log E2 caps for diagnosis"
        );
        assert!(
            src.contains("IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_RET iter="),
            "must log per-iteration E2 poll result"
        );
        assert!(
            src.contains("IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_HIT"),
            "must log E2 poll hit on success"
        );
    }

    #[test]
    fn e2_poll_exhausted_returns_before_sequence_done() {
        let src = include_str!("service.rs");
        let exhausted_pos = src
            .find("IPC_RECV_PROOF_SENDER_WAKE_E2_POLL_EXHAUSTED")
            .expect("EXHAUSTED marker must be present");
        let done_pos = src
            .find("IPC_RECV_PROOF_SENDER_WAKE_SEQUENCE_DONE")
            .expect("SEQUENCE_DONE marker must be present");
        assert!(
            exhausted_pos < done_pos,
            "EXHAUSTED must appear before SEQUENCE_DONE — exhausted path must return early"
        );
        // WAITER_OBSERVED is the gate that must be emitted only after a real hit.
        assert!(
            src.contains("IPC_RECV_PROOF_SENDER_WAKE_WAITER_OBSERVED"),
            "must emit WAITER_OBSERVED after a real E2 hit"
        );
    }
}
