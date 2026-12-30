// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-COPYOUT3 — delivery into a receiver that sleeps.
//!
//! The receiver parks through the production route behind the real trap entry; the other party
//! sends or replies through the same entry on a CPU of its own. What the receiver gets is read
//! where the kernel put it for the resume: its saved registers and its memory.

use super::*;
use crate::kernel::direct_ack_store::race_hook;

const CPU1: CpuId = CpuId(1);
/// The thread that sleeps, on CPU 3. The thread that forks is task 0 of the same process: the
/// sentinel of a CPU, which the direct routes never deliver to.
const SLEEPER: u64 = OTHER;

/// One syscall by the task that runs on `cpu`, through the trap entry with the production routes.
fn trap(
    k: &SharedKernel,
    cpu: CpuId,
    f: &mut TrapFrame,
) -> Result<(), super::super::TrapHandleError> {
    // The hosted build's stand-in for the CPU that executes.
    k.with(|s| s.set_current_cpu(cpu)).expect("online");
    crate::kernel::syscall_split::parked_routes::open(true);
    let r = crate::arch::trap_entry::dispatch_trap_entry_with_shared_kernel(
        k,
        cpu,
        crate::arch::trap_entry::ArchTrapContext {
            vector: 0x80,
            error_code: 0,
            fault_addr: 0,
            entered_from_user: true,
        },
        Some(f),
    );
    crate::kernel::syscall_split::parked_routes::open(false);
    r
}

/// [`ipc_world`] with nothing left over in the per-CPU and per-endpoint stores of the build.
fn quiet_world() -> Ipc {
    super::super::ipccall_direct_ack::reset();
    super::super::ipcreply_direct_ack::reset();
    for stash in &super::super::DISPATCH_POST_WORK_STASH {
        // SAFETY: `run` lets one of these worlds exist at a time.
        let _ = unsafe { stash.take() };
    }
    ipc_world(4)
}

const WOULD_BLOCK: usize = 7;

/// The receiver runs, and makes the same call again.
fn again(w: &Ipc, form: Form, b: Buf) -> Got {
    runs(w);
    recv_on(&w.k, CPU3, form.nr(), w.recv, b)
}

fn runs(w: &Ipc) {
    w.k.with(|s| {
        s.set_current_cpu(CPU3).expect("online");
        assert_eq!(s.dispatch_next_on_cpu(CPU3), Some(SLEEPER));
    });
}

/// How the receiver sleeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// NR 2 with metadata.
    Two,
    /// NR 5, 50 ticks, with metadata.
    Timed,
    /// NR 5, 50 ticks, registers only.
    TimedPlain,
    /// NR 2, registers only: no saved state by design.
    TwoPlain,
}
/// The forms that save what the receiver asked for.
const SAVED: [Form; 3] = [Form::Two, Form::Timed, Form::TimedPlain];
/// Those of them a reply finds asleep by the acknowledgement of its receive.
const ACKNOWLEDGED: [Form; 2] = [Form::Two, Form::Timed];

impl Form {
    fn nr(self) -> Nr {
        match self {
            Form::Two | Form::TwoPlain => Nr::Two,
            _ => Nr::Timed,
        }
    }
    fn v2(self) -> bool {
        matches!(self, Form::Two | Form::Timed)
    }
}

fn asleep(k: &SharedKernel, tid: u64) -> bool {
    matches!(
        status(k, tid),
        Some(TaskStatus::Blocked(WaitReason::EndpointReceive(_)))
    )
}

fn park_on(w: &Ipc, form: Form, cap: CapId, b: Buf) {
    let mut f = frame(form.nr(), cap, b);
    trap(&w.k, CPU3, &mut f).expect("the park");
    assert!(asleep(&w.k, SLEEPER), "{form:?}: {:?}", f.error_code());
}

fn park(w: &Ipc, form: Form, b: Buf) {
    park_on(w, form, w.recv, b);
}

/// NR 1 or NR 6 by `from` through the trap entry: how the trap ended, and the sender's error.
fn send_now(
    w: &Ipc,
    from: u64,
    kind: Kind,
    data: &[u8],
) -> (Result<(), super::super::TrapHandleError>, Option<usize>) {
    let mut raw = Vec::new();
    if kind != Plain {
        raw.extend_from_slice(&OPCODE.to_le_bytes());
    }
    raw.extend_from_slice(data);
    let i = who(from);
    let (nr, last) = match kind {
        Plain => (Syscall::IpcSend, NO_CAP as usize),
        Grant => (Syscall::IpcSend, w.grant[i].0 as usize),
        Call => (Syscall::IpcCall, w.reply_recv[i].0 as usize),
    };
    store(&w.k, asid_of(&w.k, from), SEND_BUF, &raw);
    let mut f = TrapFrame::new(
        nr as usize,
        [w.send[i].0 as usize, SEND_BUF, raw.len(), 0, 0, last],
    );
    let r = trap(&w.k, cpu_of(from), &mut f);
    (r, f.error_code())
}

fn sent(from: u64, kind: Kind, data: &[u8]) -> Sent {
    Sent {
        from,
        kind,
        data: data.to_vec(),
    }
}

/// The receiver was woken: what it finds in its registers when it runs.
fn resumed(w: &Ipc) -> Got {
    assert_eq!(
        status(&w.k, SLEEPER),
        Some(TaskStatus::Runnable),
        "the receiver was not woken"
    );
    assert!(w.k.receiver_has_scheduler_membership_split_read(SLEEPER));
    let regs = w.k.with(|s| {
        s.with_tcbs(|t| {
            let t = t.iter().flatten().find(|t| t.tid.0 == SLEEPER);
            t.expect("there").user_context.user_gprs
        })
    });
    match regs[2] {
        0 => Ok((regs[0], regs[7], regs[3])),
        e => Err(e),
    }
}

/// The capability a delivery reported, from where this form reports it.
fn cap_reported(w: &Ipc, form: Form, b: Buf, got: (usize, usize, usize)) -> u64 {
    match b.meta {
        Some(m) if form.v2() => {
            let at = m - (P - PG);
            let bytes = &window_of(&w.k, asid_of(&w.k, SLEEPER))[at + 16..at + 24];
            u64::from_le_bytes(bytes.try_into().expect("eight"))
        }
        _ => got.2 as u64,
    }
}

/// The first call of the sleeper returned exactly `sent`. Returns the capability it carried.
fn got_it(w: &Ipc, form: Form, b: Buf, got: Got, sent: &Sent) -> u64 {
    let got = got.unwrap_or_else(|e| panic!("the sleeping call answered error {e}"));
    if form.v2() {
        assert_eq!(got.0, 0);
    } else {
        assert_eq!((got.0, got.1), (sent.from as usize, sent.data.len()));
    }
    let cap = cap_reported(w, form, b, got);
    match sent.kind {
        Plain => assert_eq!(cap, NO_CAP),
        Grant => assert_eq!(
            held(&w.k, SLEEPER, cap).expect("held").object,
            w.granted[who(sent.from)]
        ),
        Call => assert!(matches!(
            held(&w.k, SLEEPER, cap).expect("held").object,
            CapObject::Reply { .. }
        )),
    }
    same_bytes(
        &window_of(&w.k, asid_of(&w.k, SLEEPER)),
        &image(form, b, sent, cap),
        "the receiver",
    );
    cap
}

/// The receiver's memory after `sent` went into `b`.
fn image(form: Form, b: Buf, sent: &Sent, cap: u64) -> Vec<u8> {
    let mut want = untouched();
    if form.v2() {
        // A delivery into a sleeper leaves the status word and the message flags zero.
        let mut meta = meta_of(sent, cap);
        meta[..8].fill(0);
        meta[10..12].fill(0);
        put(&mut want, b.meta.expect("v2"), &meta);
    }
    put(&mut want, b.ptr, &sent.data);
    want
}

/// The sleeper's other thread stores to `va`: the page is private afterwards.
fn private_by_other(k: &K, va: usize) {
    let page = super::super::CowPage {
        cpu: CPU0,
        tid: RECEIVER,
        asid: asid_of(k, RECEIVER),
        page: VirtAddr((va & !(PG - 1)) as u64),
        parked: None,
    };
    let r = k.cow_private_copy_split(page, true);
    assert!(matches!(r, CowRecovery::Committed { .. }), "{r:?}");
}

/// Which outputs lie in memory shared by the fork.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shares {
    Nothing,
    Meta,
    Payload,
    Both,
}
use Shares::{Both, Meta, Nothing, Payload};

fn fork_asleep(w: &Ipc, b: Buf, shares: Shares) -> u64 {
    let child = fork(&w.k);
    let keep: Vec<usize> = [
        (matches!(shares, Meta | Both), b.meta.map(|m| pages(m, 40))),
        (matches!(shares, Payload | Both), Some(pages(b.ptr, b.len))),
    ]
    .into_iter()
    .filter(|(yes, _)| *yes)
    .flat_map(|(_, p)| p.unwrap_or_default())
    .collect();
    for va in ALL.into_iter().filter(|va| !keep.contains(va)) {
        private_by_other(&w.k, va);
    }
    child
}

// ── P1: the output is shared before the sender looks at it ───────────────────────────────────

fn asleep_and_shared(kind: Kind) {
    run(move || {
        for form in SAVED {
            for shares in [Nothing, Meta, Payload, Both] {
                if shares == Meta && !form.v2() {
                    continue;
                }
                let why = std::format!("{kind:?} {form:?} {shares:?}");
                let w = quiet_world();
                let b = buffers(Layout::TwoPages, form.v2(), 24);
                park(&w, form, b);
                let child = fork_asleep(&w, b, shares);
                let m = sent(S1, kind, &data(3, 24));
                let (trapped, error) = send_now(&w, S1, kind, &m.data);
                assert_eq!((trapped, error), (Ok(()), None), "{why}: the sender");
                got_it(&w, form, b, resumed(&w), &m);
                same_bytes(
                    &window_of(&w.k, asid_of(&w.k, child)),
                    &untouched(),
                    "the child",
                );
                assert_eq!(depth(&w), 0, "{why}");
            }
        }
    });
}

#[test]
fn p1_plain() {
    asleep_and_shared(Plain);
}

#[test]
fn p1_grant() {
    asleep_and_shared(Grant);
}

#[test]
fn p1_call() {
    asleep_and_shared(Call);
}

/// A delivery that is refused for good (the output is gone) leaves the receive as it was: with
/// the memory back, the next message arrives.
#[test]
fn p1_a_refused_delivery_gives_the_receive_back() {
    run(|| {
        for form in [Form::Two, Form::TimedPlain] {
            for kind in [Plain, Grant, Call] {
                let w = quiet_world();
                let b = buffers(Layout::TwoPages, form.v2(), 24);
                park(&w, form, b);
                let asid = asid_of(&w.k, SLEEPER);
                let old = page(&w.k, SLEEPER, b.ptr).expect("mapped");
                let protect = |flags| {
                    let at = VirtAddr((b.ptr & !(PG - 1)) as u64);
                    w.k.with(|s| {
                        s.with_user_spaces_mut(|v| {
                            v.get_mut(asid)
                                .expect("space")
                                .restore_page_range_flags_in_place(at, 1, flags)
                        })
                    })
                };
                protect(PageFlags {
                    write: false,
                    ..old.flags
                });
                let (trapped, error) = send_now(&w, S1, kind, &data(4, 8));
                assert_eq!(trapped, Ok(()));
                assert!(
                    error.is_some(),
                    "{kind:?}: a read-only page is no destination"
                );
                assert!(asleep(&w.k, SLEEPER), "{kind:?}: nothing was delivered");
                no_envelope_of(&w, S1);
                protect(old.flags);
                let m = sent(S2, Plain, &data(5, 24));
                assert_eq!(send_now(&w, S2, Plain, &m.data), (Ok(()), None));
                assert_eq!(
                    (depth(&w), status(&w.k, SLEEPER)),
                    (0, Some(TaskStatus::Runnable)),
                    "{form:?} {kind:?}: the next message is accepted and the sleeper stays asleep"
                );
                got_it(&w, form, b, resumed(&w), &m);
            }
        }
    });
}

// ── P2: the fork comes during the delivery ───────────────────────────────────────────────────

struct During {
    trapped: Result<(), super::super::TrapHandleError>,
    error: Option<usize>,
    child: Option<Asid>,
    /// The sibling was seen waiting for the lock the writer holds: the two overlapped.
    waited: bool,
}

/// `act` with a clone by a sibling's CPU just before output byte `cut`. The writer goes on when
/// the sibling waits for the VM lock or is done.
fn clone_at(
    w: &Ipc,
    cut: usize,
    act: impl FnOnce() -> (Result<(), super::super::TrapHandleError>, Option<usize>),
) -> During {
    enum Says {
        Waits,
        Done(Asid),
    }
    let k: &SharedKernel = &w.k;
    let parent = asid_of(&w.k, SLEEPER);
    let vm_lock = w.k.with(|s| {
        // SAFETY: only the address of a field is taken.
        unsafe { super::super::KernelState::vm_split_mut_ptrs_from_raw(s) }.0 as usize
    });
    let (go, started) = mpsc::channel::<()>();
    let (say, says) = mpsc::channel::<Says>();
    let says = Rc::new(says);
    let first = Rc::new(RefCell::new(None));
    let (trapped, error) = std::thread::scope(|scope| {
        scope.spawn(move || {
            if started.recv().is_err() {
                return;
            }
            let (waits, told) = (say.clone(), Cell::new(false));
            crate::kernel::lock::wait_watch::watch(Some(Box::new(move |lock| {
                if lock == vm_lock && !told.replace(true) {
                    let _ = waits.send(Says::Waits);
                }
            })));
            let token = k.clone_address_space_cow_split(parent, 7).expect("clone");
            crate::kernel::lock::wait_watch::watch(None);
            let _ = say.send(Says::Done(token.child_asid));
        });
        let (says, first, count) = (says.clone(), first.clone(), Cell::new(0));
        cow_hook::watch_bytes(Some(Box::new(move |_| {
            if count.replace(count.get() + 1) == cut {
                go.send(()).expect("the sibling is there");
                let said = says.recv_timeout(Duration::from_secs(20));
                *first.borrow_mut() = Some(said.expect("it waits or is done"));
            }
        })));
        let r = act();
        cow_hook::watch_bytes(None);
        r
    });
    let first = first.borrow_mut().take();
    let waited = matches!(first, Some(Says::Waits));
    let mut child = match first {
        Some(Says::Done(child)) => Some(child),
        _ => None,
    };
    while child.is_none() {
        match says.try_recv() {
            Ok(Says::Done(asid)) => child = Some(asid),
            Ok(Says::Waits) => {}
            Err(_) => break,
        }
    }
    During {
        trapped,
        error,
        child,
        waited,
    }
}

/// The child holds none of the delivery or all of it.
fn child_is_coherent(w: &Ipc, child: Asid, all: &[u8], why: &str) {
    let got = window_of(&w.k, child);
    if got != untouched() {
        same_bytes(&got, all, why);
    }
}

fn forked_during(kind: Kind) {
    run(move || {
        for form in SAVED {
            let w = quiet_world();
            let b = buffers(Layout::TwoPages, form.v2(), 24);
            let bytes = 24 + if form.v2() { 40 } else { 0 };
            drop(w);
            for cut in [0, 1, 23, 24, 40, 63].into_iter().filter(|c| *c < bytes) {
                let why = std::format!("{kind:?} {form:?} fork before byte {cut}");
                let w = quiet_world();
                park(&w, form, b);
                let m = sent(S1, kind, &data(6, 24));
                let r = clone_at(&w, cut, || send_now(&w, S1, kind, &m.data));
                assert_eq!(r.trapped, Ok(()), "{why}: the trap entry's fatal channel");
                assert_eq!(r.error, None, "{why}: the sender");
                let cap = got_it(&w, form, b, resumed(&w), &m);
                let child = r.child.expect("the fork ran");
                assert!(
                    r.waited,
                    "{why}: no overlap was seen, the case shows nothing"
                );
                child_is_coherent(&w, child, &image(form, b, &m, cap), &why);
            }
        }
    });
}

#[test]
fn p2_fork_during_plain() {
    forked_during(Plain);
}

#[test]
fn p2_fork_during_grant() {
    forked_during(Grant);
}

#[test]
fn p2_fork_during_call() {
    forked_during(Call);
}

/// The receiver has no slot for the capability. The message is queued and the receiver told to
/// receive again, as if it had not slept: what it lacks is its own to find.
#[test]
fn p2_no_slot_for_the_capability() {
    run(|| {
        for form in SAVED {
            for kind in [Grant, Call] {
                let w = quiet_world();
                let b = buffers(Layout::TwoPages, form.v2(), 24);
                park(&w, form, b);
                let taken = take(&w.k, Out::Slots, 0);
                let (trapped, error) = send_now(&w, S1, kind, &data(7, 8));
                assert_eq!(
                    trapped,
                    Ok(()),
                    "{form:?} {kind:?}: the trap entry's fatal channel"
                );
                assert_eq!(error, None, "{form:?} {kind:?}: the message was accepted");
                assert_eq!((depth(&w), resumed(&w)), (1, Err(WOULD_BLOCK)));
                drop(taken);
                let m = sent(S1, kind, &data(7, 8));
                delivered(&w, SLEEPER, b, again(&w, form, b), &m);
            }
        }
    });
}

// ── NR 7 into a sleeping caller ──────────────────────────────────────────────────────────────

struct Called {
    w: Ipc,
    reply_recv: CapId,
    /// The server's one-shot.
    reply: CapId,
}

/// The receiver has called S1, which holds the reply capability.
fn called() -> Called {
    let w = quiet_world();
    let (send, reply_recv, recv) = w.k.with(|s| {
        let (_, send, recv) = s.create_endpoint(4).expect("endpoint");
        let (_, _, reply) = s.create_endpoint(2).expect("reply endpoint");
        let recv = s.grant_capability_task_to_task(0, recv, S1).expect("recv");
        (send, reply, recv)
    });
    store(&w.k, asid_of(&w.k, SLEEPER), OTHER_BUF, b"\0\0ask");
    let mut f = TrapFrame::new(
        Syscall::IpcCall as usize,
        [send.0 as usize, OTHER_BUF, 5, 0, 0, reply_recv.0 as usize],
    );
    trap(&w.k, CPU3, &mut f).expect("the call");
    assert_eq!(f.error_code(), None, "the call");
    let b = Buf {
        ptr: SEND_BUF,
        len: 8,
        meta: None,
    };
    let got = recv_on(&w.k, CPU1, Nr::Probe, recv, b).expect("the request");
    let reply = CapId(got.2 as u64);
    assert!(matches!(
        held(&w.k, S1, reply.0).expect("held").object,
        CapObject::Reply { .. }
    ));
    Called {
        w,
        reply_recv,
        reply,
    }
}

fn reply_now(
    c: &Called,
    data: &[u8],
    grant: bool,
) -> (Result<(), super::super::TrapHandleError>, Option<usize>) {
    store(&c.w.k, asid_of(&c.w.k, S1), SEND_BUF, data);
    let last = if grant { c.w.grant[0].0 } else { NO_CAP } as usize;
    let mut f = TrapFrame::new(
        Syscall::IpcReply as usize,
        [c.reply.0 as usize, SEND_BUF, data.len(), 0, 0, last],
    );
    let r = trap(&c.w.k, CPU1, &mut f);
    (r, f.error_code())
}

/// [`reply_now`] as the RISC-V bridge does it, which drains what a finished syscall left.
fn reply_and_drain(
    c: &Called,
    data: &[u8],
    grant: bool,
) -> (Result<(), super::super::TrapHandleError>, Option<usize>) {
    let (r, error) = reply_now(c, data, grant);
    (
        r.and_then(|()| c.w.k.drain_dispatch_post_work(CPU1, None).map(|_| ())),
        error,
    )
}

/// What the caller finds: the payload, and the metadata's length, sender and capability.
fn answered(
    c: &Called,
    form: Form,
    b: Buf,
    data: &[u8],
    grant: bool,
    child: Option<Asid>,
    why: &str,
) {
    let w = &c.w;
    let got = resumed(w).unwrap_or_else(|e| panic!("{why}: the sleeping call answered error {e}"));
    let cap = cap_reported(w, form, b, got);
    if grant {
        assert_eq!(held(&w.k, SLEEPER, cap).expect("held").object, w.granted[0]);
    } else if !form.v2() {
        assert_eq!(cap, NO_CAP, "{why}");
    }
    let now = window_of(&w.k, asid_of(&w.k, SLEEPER));
    let mut want = untouched();
    if form.v2() {
        let m = b.meta.expect("v2");
        let meta = &now[m - (P - PG)..][..40];
        assert_eq!(
            meta[12..16],
            (data.len() as u32).to_le_bytes(),
            "{why}: length"
        );
        assert_eq!(meta[32..40], S1.to_le_bytes(), "{why}: sender");
        put(&mut want, m, meta);
    } else {
        assert_eq!((got.0, got.1), (S1 as usize, data.len()), "{why}");
    }
    put(&mut want, b.ptr, data);
    same_bytes(&now, &want, why);
    if let Some(child) = child {
        child_is_coherent(w, child, &want, why);
    }
}

fn reply_into_shared(grant: bool) {
    run(move || {
        for form in ACKNOWLEDGED {
            for shares in [Nothing, Meta, Payload, Both] {
                if shares == Meta && !form.v2() || shares == Nothing && grant {
                    continue;
                }
                let why = std::format!("reply grant={grant} {form:?} {shares:?}");
                let c = called();
                let b = buffers(Layout::TwoPages, form.v2(), 24);
                park_on(&c.w, form, c.reply_recv, b);
                let child = fork_asleep(&c.w, b, shares);
                let bytes = data(9, 24);
                let r = reply_now(&c, &bytes, grant);
                assert_eq!(r, (Ok(()), None), "{why}: the replier");
                answered(&c, form, b, &bytes, grant, None, &why);
                same_bytes(
                    &window_of(&c.w.k, asid_of(&c.w.k, child)),
                    &untouched(),
                    "the child",
                );
                assert!(
                    reply_now(&c, b"again", false).1.is_some(),
                    "{why}: one reply"
                );
            }
        }
    });
}

#[test]
fn p1_reply() {
    reply_into_shared(false);
}

#[test]
fn p1_reply_with_grant() {
    reply_into_shared(true);
}

fn forked_during_reply(grant: bool) {
    run(move || {
        for form in ACKNOWLEDGED {
            let bytes = 24 + if form.v2() { 40 } else { 0 };
            for cut in [0, 1, 23, 24, 40, 63].into_iter().filter(|c| *c < bytes) {
                let why = std::format!("reply grant={grant} {form:?} fork before byte {cut}");
                let c = called();
                let b = buffers(Layout::TwoPages, form.v2(), 24);
                park_on(&c.w, form, c.reply_recv, b);
                let out = data(10, 24);
                let r = clone_at(&c.w, cut, || reply_and_drain(&c, &out, grant));
                assert_eq!(r.trapped, Ok(()), "{why}: the trap entry's fatal channel");
                assert_eq!(r.error, None, "{why}: the replier");
                let child = r.child.expect("the fork ran");
                assert!(
                    r.waited,
                    "{why}: no overlap was seen, the case shows nothing"
                );
                answered(&c, form, b, &out, grant, Some(child), &why);
            }
        }
    });
}

#[test]
fn p2_fork_during_reply() {
    forked_during_reply(false);
}

#[test]
fn p2_fork_during_reply_with_grant() {
    forked_during_reply(true);
}

/// The control of the two above, and more: the caller has the answer when the reply returns.
#[test]
fn a_reply_with_a_grant_arrives_with_the_reply() {
    run(|| {
        for form in ACKNOWLEDGED {
            let c = called();
            let b = buffers(Layout::TwoPages, form.v2(), 24);
            park_on(&c.w, form, c.reply_recv, b);
            let bytes = data(9, 24);
            assert_eq!(reply_now(&c, &bytes, true), (Ok(()), None));
            answered(&c, form, b, &bytes, true, None, "in the trap of the reply");
        }
    });
}

#[test]
fn control_a_reply_with_a_grant_arrives_when_it_is_drained() {
    run(|| {
        for form in ACKNOWLEDGED {
            let c = called();
            let b = buffers(Layout::TwoPages, form.v2(), 24);
            park_on(&c.w, form, c.reply_recv, b);
            let bytes = data(9, 24);
            assert_eq!(reply_and_drain(&c, &bytes, true), (Ok(()), None));
            answered(&c, form, b, &bytes, true, None, "drained");
        }
    });
}

/// The replier answers one sleeping caller with a capability, and with its next system call
/// sends one to another sleeper. Both arrive.
#[test]
fn two_grants_in_a_row_both_arrive() {
    run(|| {
        let c = called();
        let w = &c.w;
        let b = buffers(Layout::TwoPages, true, 24);
        park_on(w, Form::Two, c.reply_recv, b);
        // S2 sleeps on an endpoint of its own.
        let (send, recv) = w.k.with(|s| {
            s.set_current_cpu(CPU0).expect("online");
            let (_, send, recv) = s.create_endpoint(2).expect("endpoint");
            (
                s.grant_capability_task_to_task(0, send, S1).expect("send"),
                s.grant_capability_task_to_task(0, recv, S2).expect("recv"),
            )
        });
        let s2 = Buf {
            ptr: SEND_BUF,
            len: 24,
            meta: Some(SEND_BUF + 512),
        };
        let mut f = frame(Nr::Two, recv, s2);
        trap(&w.k, cpu_of(S2), &mut f).expect("S2 parks");
        assert!(asleep(&w.k, S2));
        let bytes = data(9, 24);
        assert_eq!(reply_now(&c, &bytes, true), (Ok(()), None), "the reply");
        let mut f = TrapFrame::new(
            Syscall::IpcSend as usize,
            [send.0 as usize, SEND_BUF, 8, 0, 0, w.grant[0].0 as usize],
        );
        assert_eq!(trap(&w.k, CPU1, &mut f), Ok(()));
        assert_eq!(f.error_code(), None, "the send");
        assert_eq!(
            (status(&w.k, S2), status(&w.k, SLEEPER)),
            (Some(TaskStatus::Runnable), Some(TaskStatus::Runnable)),
            "both sleepers were answered with success"
        );
        answered(&c, Form::Two, b, &bytes, true, None, "the first of two");
    });
}

/// A caller that sleeps without metadata has no acknowledgement. Its answer reaches it all the
/// same: it is woken, and finds the reply when it asks again.
#[test]
fn a_caller_without_metadata_gets_its_answer() {
    run(|| {
        for form in [Form::TimedPlain, Form::TwoPlain] {
            let c = called();
            let b = buffers(Layout::TwoPages, false, 24);
            park_on(&c.w, form, c.reply_recv, b);
            let bytes = data(9, 24);
            let r = reply_and_drain(&c, &bytes, false);
            assert_eq!(
                (r, status(&c.w.k, SLEEPER)),
                ((Ok(()), None), Some(TaskStatus::Runnable)),
                "{form:?}"
            );
        }
    });
}

// ── P3: the deadline, and a later receive ────────────────────────────────────────────────────

fn now(k: &SharedKernel) -> u64 {
    k.scheduler_tick_now_split_read()
}

/// CPU 0 runs the production scan and drain at a tick past every deadline here.
fn expire(k: &SharedKernel) {
    let t = now(k) + 1000;
    k.collect_due_ipc_timeout_work(t, t, t, CPU0);
    k.drain_reply_timeout_post_work(CPU0, t, t);
    k.drain_recv_timeout_post_work(CPU0, t);
}

/// Control: a caller's deadline while the reply holds its receive. Reply and deadline settle
/// that between them, on the record of the call.
#[test]
fn control_a_reply_beats_the_deadline_it_overlaps() {
    run(|| {
        for form in [Form::Timed] {
            let c = called();
            let b = buffers(Layout::TwoPages, form.v2(), 24);
            park_on(&c.w, form, c.reply_recv, b);
            let k = c.w.k.clone();
            race_hook::arm("receive_claimed", move || expire(&k));
            let bytes = data(9, 24);
            assert_eq!(reply_and_drain(&c, &bytes, false), (Ok(()), None));
            answered(&c, form, b, &bytes, false, None, "the reply won");
        }
    });
}

/// The deadline comes while a delivery holds the receive: the delivery wins.
fn deadline_at(site: &'static str) {
    run(move || {
        for form in [Form::Timed, Form::TimedPlain] {
            for kind in [Plain, Grant] {
                let why = std::format!("{form:?} {kind:?} at {site}");
                let w = quiet_world();
                let b = buffers(Layout::TwoPages, form.v2(), 24);
                park(&w, form, b);
                let (k, seen) = (w.k.clone(), Rc::new(Cell::new(None)));
                let after = seen.clone();
                race_hook::arm(site, move || {
                    expire(&k);
                    after.set(status(&k, SLEEPER));
                });
                let m = sent(S1, kind, &data(11, 24));
                let r = send_now(&w, S1, kind, &m.data);
                assert!(
                    matches!(seen.get(), Some(TaskStatus::Blocked(_))),
                    "{why}: the deadline took a receive that a delivery holds: {:?}",
                    seen.get()
                );
                assert_eq!(r, (Ok(()), None), "{why}: the sender");
                got_it(&w, form, b, resumed(&w), &m);
                let armed = w.k.with_task_tcbs_split_mut(|tcbs| {
                    let t = tcbs.iter().flatten().find(|t| t.tid.0 == SLEEPER);
                    t.expect("there").ipc_timeout_deadline
                });
                assert_eq!(armed, None, "{why}: the deadline ended with the receive");
            }
        }
    });
}

#[test]
fn p3_deadline_after_the_claim() {
    deadline_at("receive_claimed");
}

#[test]
fn p3_deadline_before_the_output() {
    deadline_at("parked_stored");
}

/// The same, and the receiver goes to sleep again at once, elsewhere in its memory. Whatever the
/// first call answered, the second is not completed or written to by the first one's delivery.
#[test]
fn p3_an_old_delivery_and_a_new_receive() {
    run(|| {
        let w = quiet_world();
        let b = buffers(Layout::TwoPages, true, 24);
        let again = Buf {
            ptr: P + 2 * PG + 64,
            len: 24,
            meta: Some(P + 2 * PG + 512),
        };
        park(&w, Form::Timed, b);
        let k = w.k.clone();
        let (recv, first) = (w.recv, Rc::new(Cell::new(None)));
        let answer = first.clone();
        race_hook::arm("parked_stored", move || {
            expire(&k);
            if status(&k, SLEEPER) != Some(TaskStatus::Runnable) {
                return;
            }
            k.with(|s| assert_eq!(s.dispatch_next_on_cpu(CPU3), Some(SLEEPER)));
            answer.set(Some(()));
            let mut f = frame(Nr::Two, recv, again);
            trap(&k, CPU3, &mut f).expect("the second park");
            assert!(asleep(&k, SLEEPER));
        });
        let m = sent(S1, Plain, &data(12, 24));
        let r = send_now(&w, S1, Plain, &m.data);
        assert_eq!(r, (Ok(()), None), "the sender");
        if first.get().is_some() {
            // The first call answered TimedOut and its buffers are no longer the kernel's.
            assert!(
                asleep(&w.k, SLEEPER),
                "the second receive was completed by the first one's delivery"
            );
            same_bytes(
                &window_of(&w.k, asid_of(&w.k, SLEEPER)),
                &untouched(),
                "a write into the buffers of a call that had returned",
            );
        } else {
            got_it(&w, Form::Timed, b, resumed(&w), &m);
        }
    });
}

/// Work collected before the claim, drained after it.
#[test]
fn p3_deadline_collected_before_the_claim() {
    run(|| {
        let w = quiet_world();
        let b = buffers(Layout::TwoPages, true, 24);
        park(&w, Form::Timed, b);
        let t = now(&w.k) + 1000;
        w.k.collect_due_ipc_timeout_work(t, t, t, CPU0);
        let k = w.k.clone();
        let seen = Rc::new(Cell::new(None));
        let after = seen.clone();
        race_hook::arm("receive_claimed", move || {
            k.drain_recv_timeout_post_work(CPU0, t);
            after.set(status(&k, SLEEPER));
        });
        let m = sent(S1, Plain, &data(13, 24));
        let r = send_now(&w, S1, Plain, &m.data);
        assert!(
            matches!(seen.get(), Some(TaskStatus::Blocked(_))),
            "the deadline took a receive that a delivery holds: {:?}",
            seen.get()
        );
        assert_eq!(r, (Ok(()), None));
        got_it(&w, Form::Timed, b, resumed(&w), &m);
    });
}

/// Control: the deadline of a receive that nobody holds.
#[test]
fn control_an_unclaimed_deadline_expires() {
    run(|| {
        for form in [Form::Timed, Form::TimedPlain] {
            let w = quiet_world();
            let b = buffers(Layout::TwoPages, form.v2(), 24);
            park(&w, form, b);
            expire(&w.k);
            assert_eq!(resumed(&w), Err(SyscallError::TimedOut.code()));
        }
    });
}

// ── The receiver without saved state ─────────────────────────────────────────────────────────

/// Legacy NR 2 saves no state by design. A message for it is queued and it is woken to take it.
#[test]
fn legacy_nr2_is_woken() {
    run(|| {
        let w = quiet_world();
        let b = buffers(Layout::TwoPages, false, 24);
        park(&w, Form::TwoPlain, b);
        assert_eq!(send_now(&w, S1, Plain, &data(14, 24)), (Ok(()), None));
        assert_eq!(depth(&w), 1, "the message is queued");
        assert_eq!(
            status(&w.k, SLEEPER),
            Some(TaskStatus::Runnable),
            "a sleeper without saved state is taken for one that a delivery holds"
        );
    });
}

#[path = "../parked_edges/tests.rs"]
mod edges;

#[path = "../queued_wake/tests.rs"]
mod queued_wake;
