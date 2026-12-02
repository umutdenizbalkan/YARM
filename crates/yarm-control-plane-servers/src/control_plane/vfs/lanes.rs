// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VFS-SESSION1 — bounded per-mount dispatch (audit finding F12, its blocking part).
//! Contract: `doc/VFS.md` §3.6.
//!
//! The resident VFS used to forward a request with NR 6 and then block in a receive on its
//! backend reply endpoint before it received the next client request, so one stalled backend
//! stalled every client of every mount. Two facts of ABI v16 shape the replacement:
//!
//! * the kernel delivers a backend's NR 7 to the thread that made the NR 6 and is receiving on its
//!   reply endpoint (one outstanding call per thread and reply endpoint), and a reply capability
//!   may be used only by the thread that received the request (`ReplyCapRecord::responder_tid`);
//! * no system call creates an endpoint: a process has the endpoints its spawn provisioned, and
//!   capabilities it is given.
//!
//! So VFS runs one **dispatcher** and one **lane** per backend that has its own reply endpoint:
//!
//! * The dispatcher (the main thread) is the only receiver of client requests and the only thread
//!   that replies to clients. It asks the kernel for the caller's session (NR 21), routes the
//!   request to the lane serving its mount (a path's canonical mount, an fd's open file
//!   description), and admits it to that lane's bounded queue. A request that needs no backend
//!   (a bad fd, no mount, an unknown operation) is answered at once. It never makes an NR 6, so
//!   neither a held reply nor a full backend endpoint (finding F18: NR 6 has no send timeout) can
//!   park it.
//! * A lane runs the router (`super::router`) for one job at a time: its backend calls use the
//!   lane's own reply endpoint, so a lane waits only for its own backend. Lane 0 uses VFS's
//!   spawn-provisioned reply endpoint and serves every mount without a lane of its own (initramfs,
//!   devfs, ext4); each further lane uses a reply endpoint the mount administrator gave VFS for
//!   one mount (`VFS_OP_MOUNT_STAGE_LANE`). Its replies go back through the dispatcher (the
//!   outbox), which is woken by an internal message on its own endpoint, sent with the SEND
//!   capability the administrator gave it (`VFS_OP_ADMIN_SELF_SEND`).
//!
//! **Admission and backpressure.** A lane holds one running job and at most
//! [`LANE_QUEUE_DEPTH`] waiting ones. A request for a full lane is answered `BUSY`
//! (`VFS_STATUS_ERR_BUSY`) at once: nothing was forwarded, nothing is retried. Every other lane
//! keeps its own capacity.
//!
//! **Identity and settlement.** A job carries the authenticated session (thread group and
//! incarnation, NR 21), the caller TID, the exact full-width reply capability it was received
//! with, the mount instance it was routed to and a generation unique for the life of VFS. Every
//! admitted job ends in exactly one reply attempt by the dispatcher (the router's own rule), and a
//! refused one is the client's withdrawal (it exited, or its own deadline settled the reply): the
//! job's backend effects are undone by the router where it can (an OPENAT's handle is closed).
//! While a session has a job in flight it is never reclaimed, so a reservation cannot be torn
//! down under its OPENAT; once it has none, the lane that next serves a request reclaims it, and
//! closes owed to another lane's backend are left pending for that lane.
//!
//! **Cancellation.** There is none before the backend answers: a job a backend holds holds its
//! lane, and the lane's queue fills and refuses (`BUSY`), but no other lane is affected.

use super::locked::Locked;
use super::mount_table::VfsMountTable;
use super::router::{CallResult, Router, RouterIo};
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
use yarm_fs_servers::common::fd_space::{BackendRef, SessionId};
use yarm_user_rt::ipc::Message;
use yarm_user_rt::syscall::FutexScope;

/// Lanes, lane 0 included.
pub const MAX_LANES: usize = 4;
/// Waiting jobs per lane (plus the one running).
pub const LANE_QUEUE_DEPTH: usize = 4;
/// Mount instances one lane serves (lane 0 serves every mount without a lane).
pub const MAX_LANE_INSTANCES: usize = 8;
/// The internal message a lane sends to the dispatcher's endpoint: "an outbox is waiting".
pub const VFS_INTERNAL_WAKE: u16 = 0x5653;
const LANE_STACK_BYTES: usize = 64 * 1024;
const BUSY_SESSIONS: usize = 32;

/// What a job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JobKind {
    /// A client request the router serves.
    Client,
    /// A mount commit (lane 0): its registration handshake is a backend call.
    MountCommit,
}

/// One admitted request: everything it is tied to.
#[derive(Clone, Copy)]
pub(crate) struct Job {
    pub generation: u64,
    pub kind: JobKind,
    pub msg: Message,
    pub reply_cap: u64,
    pub session: SessionId,
    pub caller_tid: u64,
    /// The mount instance the dispatcher routed it to (0 for a commit).
    pub instance: u64,
}

struct Queue {
    jobs: [Option<Job>; LANE_QUEUE_DEPTH],
    head: usize,
    len: usize,
    running: Option<Job>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            jobs: [None; LANE_QUEUE_DEPTH],
            head: 0,
            len: 0,
            running: None,
        }
    }
    fn push(&mut self, j: Job) -> bool {
        if self.len == LANE_QUEUE_DEPTH {
            return false;
        }
        self.jobs[(self.head + self.len) % LANE_QUEUE_DEPTH] = Some(j);
        self.len += 1;
        true
    }
    fn pop(&mut self) -> Option<Job> {
        if self.len == 0 {
            return None;
        }
        let j = self.jobs[self.head].take();
        self.head = (self.head + 1) % LANE_QUEUE_DEPTH;
        self.len -= 1;
        j
    }
}

/// A lane's reply, handed to the dispatcher (the only thread that may use a reply capability).
#[derive(Clone, Copy)]
enum Outbox {
    Empty,
    Posted { cap: u64, msg: Message },
    Done(bool),
}

/// Counters a witness reads (`lane_counters`).
#[derive(Default, Clone, Copy, Debug)]
pub struct LaneCounters {
    pub admitted: u64,
    pub refused_busy: u64,
    pub completed: u64,
    pub backend_calls: u64,
    /// Wakes of the dispatcher that found it not receiving (re-sent).
    pub wake_retries: u64,
}

pub(crate) struct Lane {
    queue: Locked<Queue>,
    job_word: AtomicU32,
    outbox: Locked<Outbox>,
    outbox_word: AtomicU32,
    /// The lane's reply endpoint (0: the lane is not running).
    reply_ep: AtomicU64,
    tid: AtomicU64,
    instances: Locked<[u64; MAX_LANE_INSTANCES]>,
    counters: Locked<LaneCounters>,
}

impl Lane {
    const fn new() -> Self {
        Self {
            queue: Locked::new(Queue::new()),
            job_word: AtomicU32::new(0),
            outbox: Locked::new(Outbox::Empty),
            outbox_word: AtomicU32::new(0),
            reply_ep: AtomicU64::new(0),
            tid: AtomicU64::new(0),
            instances: Locked::new([0; MAX_LANE_INSTANCES]),
            counters: Locked::new(LaneCounters {
                admitted: 0,
                refused_busy: 0,
                completed: 0,
                backend_calls: 0,
                wake_retries: 0,
            }),
        }
    }
}

/// A reply endpoint the administrator staged for a prefix, waiting for that prefix's commit.
#[derive(Clone, Copy)]
struct StagedLane {
    prefix: [u8; 32],
    len: usize,
    reply_ep: u64,
}

/// Everything the dispatcher and the lanes share.
pub(crate) struct World {
    pub router: Router,
    pub mounts: Locked<VfsMountTable>,
    pub admin: Locked<yarm_fs_servers::common::mount_admin::MountAdmin>,
    lanes: [Lane; MAX_LANES],
    busy: Locked<[Option<(SessionId, u32)>; BUSY_SESSIONS]>,
    staged_lanes: Locked<[Option<StagedLane>; MAX_LANES]>,
    /// VFS-SESSION1: backend ADMIN SEND capabilities staged per prefix, taken at commit.
    staged_admins: Locked<[Option<StagedLane>; MAX_LANES]>,
    /// The SEND capability for VFS's own endpoint (0 until the administrator gave it).
    pub self_send: AtomicU64,
    pub admin_recv: Option<u64>,
    generation: AtomicU64,
}

impl World {
    pub(crate) fn new(router: Router, mounts: VfsMountTable, admin_recv: Option<u64>) -> Self {
        Self {
            router,
            mounts: Locked::new(mounts),
            admin: Locked::new(yarm_fs_servers::common::mount_admin::MountAdmin::new()),
            lanes: [const { Lane::new() }; MAX_LANES],
            busy: Locked::new([None; BUSY_SESSIONS]),
            staged_lanes: Locked::new([None; MAX_LANES]),
            staged_admins: Locked::new([None; MAX_LANES]),
            self_send: AtomicU64::new(0),
            admin_recv,
            generation: AtomicU64::new(1),
        }
    }

    /// The lane serving `instance`: its own, or lane 0.
    pub(crate) fn lane_of(&self, instance: u64) -> usize {
        for (i, lane) in self.lanes.iter().enumerate().skip(1) {
            if lane.reply_ep.load(SeqCst) != 0
                && lane.instances.with_lock(|v| v.contains(&instance))
            {
                return i;
            }
        }
        0
    }

    #[cfg(test)]
    pub(crate) fn lane_counters(&self, lane: usize) -> LaneCounters {
        self.lanes[lane].counters.with_lock(|c| *c)
    }

    fn session_busy(&self, s: SessionId) -> bool {
        self.busy
            .with_lock(|b| b.iter().flatten().any(|(x, n)| *x == s && *n > 0))
    }

    fn busy_adjust(&self, s: SessionId, up: bool) {
        self.busy.with_lock(|b| {
            if let Some(e) = b.iter_mut().flatten().find(|(x, _)| *x == s) {
                e.1 = if up { e.1 + 1 } else { e.1.saturating_sub(1) };
                if e.1 == 0 {
                    for slot in b.iter_mut() {
                        if matches!(slot, Some((x, 0)) if *x == s) {
                            *slot = None;
                        }
                    }
                }
                return;
            }
            if up && let Some(slot) = b.iter_mut().find(|x| x.is_none()) {
                *slot = Some((s, 1));
            }
        });
    }

    /// VFS-SESSION1: record the backend ADMIN SEND capability the administrator staged for
    /// `prefix` (the mount's delegated-session admission, `VFS_OP_MOUNT_STAGE_ADMIN`); the commit
    /// of that prefix takes it.
    pub(crate) fn stage_admin(&self, prefix: &[u8], cap: u64) -> bool {
        if prefix.len() > 32 {
            return false;
        }
        let mut p = [0u8; 32];
        p[..prefix.len()].copy_from_slice(prefix);
        self.staged_admins
            .with_lock(|s| match s.iter_mut().find(|x| x.is_none()) {
                Some(slot) => {
                    *slot = Some(StagedLane {
                        prefix: p,
                        len: prefix.len(),
                        reply_ep: cap,
                    });
                    true
                }
                None => false,
            })
    }

    /// VFS-SESSION1: take the ADMIN SEND capability staged for exactly `prefix`, once.
    pub(crate) fn take_staged_admin(&self, prefix: &[u8]) -> Option<u64> {
        self.staged_admins.with_lock(|s| {
            let slot = s
                .iter_mut()
                .find(|x| matches!(x, Some(l) if &l.prefix[..l.len] == prefix))?;
            slot.take().map(|l| l.reply_ep)
        })
    }

    /// Record a reply endpoint the administrator staged for `prefix`.
    pub(crate) fn stage_lane(&self, prefix: &[u8], reply_ep: u64) -> bool {
        if prefix.len() > 32 {
            return false;
        }
        let mut p = [0u8; 32];
        p[..prefix.len()].copy_from_slice(prefix);
        self.staged_lanes
            .with_lock(|s| match s.iter_mut().find(|x| x.is_none()) {
                Some(slot) => {
                    *slot = Some(StagedLane {
                        prefix: p,
                        len: prefix.len(),
                        reply_ep,
                    });
                    true
                }
                None => false,
            })
    }

    /// After `prefix` was committed as `instance`: start the lane staged for it, if any. Returns
    /// the lane index.
    pub(crate) fn start_lane_for(&'static self, prefix: &[u8], instance: u64) -> Option<usize> {
        let ep = self.staged_lanes.with_lock(|s| {
            let slot = s
                .iter_mut()
                .find(|x| matches!(x, Some(l) if &l.prefix[..l.len] == prefix))?;
            slot.take().map(|l| l.reply_ep)
        })?;
        let lane = (1..MAX_LANES).find(|i| self.lanes[*i].reply_ep.load(SeqCst) == 0)?;
        self.lanes[lane].instances.with_lock(|v| v[0] = instance);
        if !spawn_lane(self, lane, ep) {
            self.lanes[lane].instances.with_lock(|v| v[0] = 0);
            return None;
        }
        Some(lane)
    }

    fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, SeqCst)
    }
}

// ── the dispatcher ──────────────────────────────────────────────────────────────────────────

/// What the dispatcher did with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
    Queued { lane: usize, generation: u64 },
    Busy { lane: usize },
}

/// Admit `job` to `lane`, or refuse it as busy. The caller answers a refusal.
pub(crate) fn admit(world: &World, lane: usize, mut job: Job) -> Admission {
    job.generation = world.next_generation();
    let l = &world.lanes[lane];
    let ok = l.queue.with_lock(|q| q.push(job));
    if !ok {
        l.counters.with_lock(|c| c.refused_busy += 1);
        return Admission::Busy { lane };
    }
    if job.kind == JobKind::Client {
        world.busy_adjust(job.session, true);
    }
    l.counters.with_lock(|c| c.admitted += 1);
    l.job_word.fetch_add(1, SeqCst);
    let _ = yarm_user_rt::syscall::futex_wake(l.job_word.as_ptr(), 1, FutexScope::Private);
    Admission::Queued {
        lane,
        generation: job.generation,
    }
}

/// Perform every reply a lane posted (the dispatcher's half of the outbox).
pub(crate) fn drain_outboxes(world: &World) {
    for l in &world.lanes {
        let posted = l.outbox.with_lock(|o| match *o {
            Outbox::Posted { cap, msg } => Some((cap, msg)),
            _ => None,
        });
        let Some((cap, msg)) = posted else {
            continue;
        };
        super::service::vp1_note(super::service::Vp1Event::ClientReply);
        // SAFETY: the one-shot reply capability this dispatcher received the request with.
        let ok = match unsafe { yarm_user_rt::syscall::ipc_reply_settled(cap, &msg) } {
            Ok(()) => true,
            Err(err) => {
                yarm_user_rt::user_log!("VFS_CLIENT_REPLY_REFUSED reply_cap={} err={:?}", cap, err);
                false
            }
        };
        l.outbox.with_lock(|o| *o = Outbox::Done(ok));
        l.outbox_word.fetch_add(1, SeqCst);
        let _ = yarm_user_rt::syscall::futex_wake(l.outbox_word.as_ptr(), 1, FutexScope::Private);
    }
}

/// The dispatcher's [`RouterIo`] for a request that needs no backend: replies directly, owns no
/// backend (housekeeping defers every close to the lanes), never calls one.
pub(crate) struct DispatcherIo<'w> {
    pub world: &'w World,
}

impl RouterIo for DispatcherIo<'_> {
    fn call_backend(&mut self, backend: BackendRef, label: &str, request: &Message) -> CallResult {
        // Routing sends every request that names a backend to its lane; reaching here is a bug,
        // answered without touching the backend.
        yarm_user_rt::user_log!(
            "VFS_DISPATCHER_BACKEND_CALL_REFUSED op={} target={} instance={}",
            request.opcode,
            label,
            backend.instance
        );
        CallResult::NotDelivered
    }
    fn reply_client(&mut self, reply_cap: u64, reply: &Message) -> bool {
        super::service::vp1_note(super::service::Vp1Event::ClientReply);
        // SAFETY: the reply capability this thread received the request with.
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
    fn caller_session(&mut self, reply_cap: u64) -> Option<(SessionId, u64)> {
        caller_session(reply_cap)
    }
    fn session_alive(&mut self, s: SessionId) -> Option<bool> {
        session_alive(s)
    }
    fn relinquish(
        &mut self,
        cap: u64,
    ) -> Result<yarm_user_rt::syscall::CapRelinquishOutcome, yarm_user_rt::syscall::SyscallError>
    {
        yarm_user_rt::grant_release::relinquish_now(cap)
    }
    fn owns_instance(&self, _instance: u64) -> bool {
        false
    }
    fn session_busy(&self, s: SessionId) -> bool {
        self.world.session_busy(s)
    }
}

pub(crate) fn caller_session(reply_cap: u64) -> Option<(SessionId, u64)> {
    match yarm_user_rt::syscall::ipc_caller_session(reply_cap) {
        Ok((thread_group_id, incarnation, tid)) => Some((
            SessionId {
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

fn session_alive(s: SessionId) -> Option<bool> {
    super::service::vp1_note(super::service::Vp1Event::Liveness);
    match yarm_user_rt::syscall::ipc_session_live_threads(s.thread_group_id, s.incarnation) {
        Ok(n) => Some(n > 0),
        Err(_) => None,
    }
}

// ── a lane ──────────────────────────────────────────────────────────────────────────────────

struct LaneIo {
    world: &'static World,
    lane: usize,
    reply_ep: u64,
}

impl RouterIo for LaneIo {
    fn call_backend(&mut self, backend: BackendRef, label: &str, request: &Message) -> CallResult {
        self.world.lanes[self.lane]
            .counters
            .with_lock(|c| c.backend_calls += 1);
        super::service::vp1_note(super::service::Vp1Event::BackendCall);
        vfs_trace!(
            "VFS_FORWARD_CALL op={} target={} send_cap={} reply_cap={} instance={} lane={}",
            request.opcode,
            label,
            backend.cap,
            self.reply_ep,
            backend.instance,
            self.lane
        );
        // SAFETY: VFS's backend capability and this lane's own reply endpoint.
        if let Err(err) =
            unsafe { yarm_user_rt::syscall::ipc_call(backend.cap, self.reply_ep, request) }
        {
            yarm_user_rt::user_log!(
                "VFS_FORWARD_CALL_FAIL op={} lane={} err={:?}",
                request.opcode,
                self.lane,
                err
            );
            return CallResult::NotDelivered;
        }
        super::service::vp1_note(super::service::Vp1Event::BackendRecv);
        // A blocking receive, never a timed one: a receive deadline on the reply endpoint is the
        // kernel's deadline for the reply itself (it settles the record), so a bounded wait here
        // would abandon a slow backend's answer.
        // SAFETY: this lane's own reply endpoint; only this thread receives on it.
        match unsafe { yarm_user_rt::syscall::ipc_recv_v2(self.reply_ep) } {
            Ok(Some(received)) => {
                vfs_trace!(
                    "VFS_BACKEND_REPLY op={} len={} sender_tid={} transferred_cap={} lane={}",
                    request.opcode,
                    received.message.len,
                    received.sender_tid,
                    received.transferred_cap.unwrap_or(0),
                    self.lane
                );
                CallResult::Reply {
                    message: received.message,
                    has_cap: received.transferred_cap.is_some() || received.reply_cap.is_some(),
                    transferred_cap: received.transferred_cap,
                }
            }
            other => {
                yarm_user_rt::user_log!(
                    "VFS_BACKEND_REPLY_RECV_FAIL op={} lane={} ok_none={}",
                    request.opcode,
                    self.lane,
                    other.is_ok() as u8
                );
                CallResult::NoReply
            }
        }
    }

    fn reply_client(&mut self, reply_cap: u64, reply: &Message) -> bool {
        let l = &self.world.lanes[self.lane];
        let mut seen = l.outbox_word.load(SeqCst);
        l.outbox.with_lock(|o| {
            *o = Outbox::Posted {
                cap: reply_cap,
                msg: *reply,
            }
        });
        let wake = yarm_user_rt::ipc::Message::with_header(0, VFS_INTERNAL_WAKE, 0, None, &[]).ok();
        let self_send = self.world.self_send.load(SeqCst);
        // VFS's endpoint is synchronous: a wake is delivered only to a dispatcher blocked in its
        // receive, and a timed-out one is NOT queued. So the wake is re-sent until one is
        // delivered (after which the dispatcher drains this outbox when it receives it) or the
        // dispatcher has already drained it on another message's account. A lost wake would
        // otherwise park this lane, and the client, until some other message arrived.
        let mut woken = wake.is_none() || self_send == 0;
        loop {
            let done = l.outbox.with_lock(|o| match *o {
                Outbox::Done(ok) => {
                    *o = Outbox::Empty;
                    Some(ok)
                }
                _ => None,
            });
            if let Some(ok) = done {
                return ok;
            }
            if !woken {
                if let Some(m) = &wake {
                    // SAFETY: VFS's own endpoint; one tick, then this loop looks again.
                    let r =
                        unsafe { yarm_user_rt::syscall::ipc_send_timeout_ticks(self_send, m, 1) };
                    match r {
                        Ok(()) => woken = true,
                        Err(err) => {
                            let n = l.counters.with_lock(|c| {
                                c.wake_retries += 1;
                                c.wake_retries
                            });
                            if n == 100 || n % 1000 == 0 {
                                yarm_user_rt::user_log!(
                                    "VFS_LANE_WAKE_STALLED lane={} retries={} err={:?}",
                                    self.lane,
                                    n,
                                    err
                                );
                            }
                        }
                    }
                }
                continue;
            }
            let _ = yarm_user_rt::syscall::futex_wait(
                l.outbox_word.as_ptr(),
                seen,
                FutexScope::Private,
            );
            seen = l.outbox_word.load(SeqCst);
        }
    }

    fn caller_session(&mut self, reply_cap: u64) -> Option<(SessionId, u64)> {
        caller_session(reply_cap)
    }
    fn session_alive(&mut self, s: SessionId) -> Option<bool> {
        session_alive(s)
    }
    fn relinquish(
        &mut self,
        cap: u64,
    ) -> Result<yarm_user_rt::syscall::CapRelinquishOutcome, yarm_user_rt::syscall::SyscallError>
    {
        yarm_user_rt::grant_release::relinquish_now(cap)
    }
    fn owns_instance(&self, instance: u64) -> bool {
        self.world.lane_of(instance) == self.lane
    }
    fn session_busy(&self, s: SessionId) -> bool {
        self.world.session_busy(s)
    }
}

/// Run lane `lane` for ever: take a job, serve it, settle it.
fn lane_loop(world: &'static World, lane: usize) -> ! {
    let l = &world.lanes[lane];
    let mut io = LaneIo {
        world,
        lane,
        reply_ep: l.reply_ep.load(SeqCst),
    };
    loop {
        let seen = l.job_word.load(SeqCst);
        let job = l.queue.with_lock(|q| {
            let j = q.pop();
            q.running = j;
            j
        });
        let Some(job) = job else {
            let _ =
                yarm_user_rt::syscall::futex_wait(l.job_word.as_ptr(), seen, FutexScope::Private);
            continue;
        };
        match job.kind {
            // A job admitted for a mount instance this lane no longer serves (the mount was
            // replaced between admission and now) is refused BUSY without touching any backend:
            // the client's retry is routed afresh. Every backend call stays on its own lane.
            JobKind::Client if world.lane_of(job.instance) != lane => {
                yarm_user_rt::user_log!(
                    "VFS_LANE_STALE_INSTANCE lane={} instance={} generation={} op={}",
                    lane,
                    job.instance,
                    job.generation,
                    job.msg.opcode
                );
                if let Some(reply) = super::service::lane_busy_message(&job.msg) {
                    let _ = io.reply_client(job.reply_cap, &reply);
                }
                world.busy_adjust(job.session, false);
            }
            JobKind::Client => {
                world.router.handle_session(
                    &mut io,
                    &world.mounts,
                    &job.msg,
                    job.reply_cap,
                    job.session,
                    job.caller_tid,
                );
                world.busy_adjust(job.session, false);
            }
            JobKind::MountCommit => {
                let status =
                    super::service::commit_mount(world, &mut io_handshake(io.reply_ep), &job);
                let _ =
                    io.reply_client(job.reply_cap, &super::service::mount_status_message(status));
            }
        }
        l.queue.with_lock(|q| q.running = None);
        l.counters.with_lock(|c| c.completed += 1);
    }
}

fn io_handshake(reply_ep: u64) -> super::service::MountHandshakeIo {
    super::service::MountHandshakeIo {
        reply_recv_cap: reply_ep,
    }
}

// Lane threads: a static stack and TLS area each; the thread reads its lane from LANE_START.
static mut LANE_STACKS: [[u8; LANE_STACK_BYTES]; MAX_LANES] = [[0; LANE_STACK_BYTES]; MAX_LANES];
static mut LANE_TLS: [[u8; 256]; MAX_LANES] = [[0; 256]; MAX_LANES];
static LANE_START_WORLD: AtomicUsize = AtomicUsize::new(0);
static LANE_START_INDEX: AtomicUsize = AtomicUsize::new(usize::MAX);
static LANE_STARTED: AtomicU32 = AtomicU32::new(0);

/// Start lane `lane` on `reply_ep`. One start at a time (the dispatcher's start of lane 0, or a
/// commit on lane 0): the lane acknowledges before this returns.
pub(crate) fn spawn_lane(world: &'static World, lane: usize, reply_ep: u64) -> bool {
    world.lanes[lane].reply_ep.store(reply_ep, SeqCst);
    LANE_START_WORLD.store(world as *const World as usize, SeqCst);
    LANE_START_INDEX.store(lane, SeqCst);
    let before = LANE_STARTED.load(SeqCst);
    // SAFETY: each lane's stack and TLS are its own static areas, used by no one else, and the
    // lane never exits.
    let (stack, tls) = unsafe {
        (
            core::ptr::addr_of_mut!(LANE_STACKS[lane]) as usize,
            core::ptr::addr_of_mut!(LANE_TLS[lane]) as usize,
        )
    };
    let top = (stack + LANE_STACK_BYTES) & !0xF;
    // SAFETY: a valid entry and a writable stack that outlives the thread.
    let tid = match unsafe { yarm_user_rt::syscall::spawn_thread(tls, top, lane_entry()) } {
        Ok(t) => t,
        Err(err) => {
            yarm_user_rt::user_log!("VFS_LANE_SPAWN_FAIL lane={} err={:?}", lane, err);
            world.lanes[lane].reply_ep.store(0, SeqCst);
            return false;
        }
    };
    while LANE_STARTED.load(SeqCst) == before {
        let _ =
            yarm_user_rt::syscall::futex_wait(LANE_STARTED.as_ptr(), before, FutexScope::Private);
    }
    world.lanes[lane].tid.store(tid, SeqCst);
    yarm_user_rt::user_log!(
        "VFS_LANE_START lane={} tid={} reply_ep={} instance={}",
        lane,
        tid,
        reply_ep,
        world.lanes[lane].instances.with_lock(|v| v[0])
    );
    true
}

extern "C" fn lane_body() -> ! {
    let world = LANE_START_WORLD.load(SeqCst) as *const World;
    let lane = LANE_START_INDEX.load(SeqCst);
    LANE_STARTED.fetch_add(1, SeqCst);
    let _ = yarm_user_rt::syscall::futex_wake(LANE_STARTED.as_ptr(), 1, FutexScope::Private);
    // SAFETY: the dispatcher leaked `World` for the life of the process before starting a lane.
    lane_loop(unsafe { &*world }, lane)
}

// The kernel starts a thread with its 16-byte-aligned stack top in `rsp`; a Rust function on
// x86_64 expects `rsp ≡ 8 mod 16` (entered by a `call`), so this trampoline makes that call.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".globl vs1_vfs_lane_trampoline",
    "vs1_vfs_lane_trampoline:",
    "call {body}",
    "ud2",
    body = sym lane_body,
);
#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn vs1_vfs_lane_trampoline() -> !;
}

fn lane_entry() -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        vs1_vfs_lane_trampoline as *const () as usize
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        lane_body as *const () as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(tid: u64) -> Job {
        Job {
            generation: 0,
            kind: JobKind::Client,
            msg: Message::with_header(0, 22, 0, None, &[]).unwrap(),
            reply_cap: 0x1_0000 + tid,
            session: SessionId {
                thread_group_id: tid,
                incarnation: 1,
            },
            caller_tid: tid,
            instance: 7,
        }
    }

    #[test]
    fn a_lane_admits_its_depth_then_refuses_busy_and_the_others_keep_their_capacity() {
        let w = World::new(Router::new(), VfsMountTable::new(), None);
        let mut gens = alloc::vec::Vec::new();
        for i in 0..LANE_QUEUE_DEPTH {
            match admit(&w, 1, job(10 + i as u64)) {
                Admission::Queued { lane, generation } => {
                    assert_eq!(lane, 1);
                    gens.push(generation);
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(admit(&w, 1, job(99)), Admission::Busy { lane: 1 });
        // Every generation is distinct and increasing.
        assert!(gens.windows(2).all(|g| g[0] < g[1]));
        // Lane 2 is untouched by lane 1 being full.
        assert!(matches!(
            admit(&w, 2, job(50)),
            Admission::Queued { lane: 2, .. }
        ));
        let c = w.lane_counters(1);
        assert_eq!((c.admitted, c.refused_busy), (LANE_QUEUE_DEPTH as u64, 1));
    }

    #[test]
    fn a_session_with_a_job_in_flight_is_busy_until_the_job_settles() {
        let w = World::new(Router::new(), VfsMountTable::new(), None);
        let j = job(42);
        assert!(!w.session_busy(j.session));
        let _ = admit(&w, 0, j);
        let _ = admit(&w, 0, j);
        assert!(w.session_busy(j.session));
        w.busy_adjust(j.session, false);
        assert!(w.session_busy(j.session), "one job still in flight");
        w.busy_adjust(j.session, false);
        assert!(!w.session_busy(j.session));
    }

    #[test]
    fn the_queue_is_fifo_and_bounded() {
        let mut q = Queue::new();
        for i in 0..LANE_QUEUE_DEPTH {
            assert!(q.push(job(i as u64)));
        }
        assert!(!q.push(job(9)));
        for i in 0..LANE_QUEUE_DEPTH {
            assert_eq!(q.pop().map(|j| j.caller_tid), Some(i as u64));
        }
        assert!(q.pop().is_none());
        assert!(q.push(job(5)));
        assert_eq!(q.pop().map(|j| j.caller_tid), Some(5));
    }

    #[test]
    fn a_staged_lane_endpoint_is_matched_to_its_prefix_only() {
        let w = World::new(Router::new(), VfsMountTable::new(), None);
        assert!(w.stage_lane(b"/ram/b", 0x77));
        assert_eq!(w.lane_of(5), 0, "nothing started yet");
        let found = w.staged_lanes.with_lock(|s| {
            s.iter()
                .flatten()
                .find(|l| &l.prefix[..l.len] == b"/ram/b")
                .map(|l| l.reply_ep)
        });
        assert_eq!(found, Some(0x77));
        let none = w
            .staged_lanes
            .with_lock(|s| s.iter().flatten().any(|l| &l.prefix[..l.len] == b"/ram"));
        assert!(!none);
    }
}
