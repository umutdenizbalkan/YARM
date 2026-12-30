// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-COPYOUT3A — a message is queued beside a receiver that sleeps, and the receiver is told to
//! receive again.
//!
//! * Q1: that wake belongs to one wait. A deadline, an exit or a later wait of the same thread
//!   that comes in between keeps what it did.
//! * Q2: the receiver needs a place in its run queue. An accepted message never leaves it with
//!   none and nobody to find it one.
//! * V1: a page that another thread has just made private is not read through an old translation.
//!
//! Every message goes in through the production routes, by the trap entry where there is one. The
//! sites at which another CPU gets its turn are the kernel's own test hooks.

use super::*;
use crate::kernel::boot::clock_copyout_tests::bytes_in;
use crate::kernel::boot::{
    FaultPolicy, FaultReportOutcome, FaultReportTarget, TerminalFaultPolicySnapshot,
};
use std::sync::{Arc, Mutex};

const SEEN: &str = "queued_wake_seen";
const PUBLISHED: &str = "queued_wake_published";
const CPU2: CpuId = CpuId(2);
const TIMED_OUT: usize = 9;

// ── The routes ───────────────────────────────────────────────────────────────────────────────

/// How a message comes to lie beside a sleeping receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// NR 1 or NR 6 finds a saved receive whose pages cannot be prepared now.
    NotReady(Kind),
    /// NR 1 finds a receive that saved nothing.
    Legacy,
    /// NR 1 by S2 while S1's delivery holds the claim. S1's is refused afterwards.
    Beside,
    /// The kernel's fault report, `NotReady`.
    Fault,
    /// NR 6: the receiver parks between admission and publication (`WaiterAppeared`).
    Appeared,
    /// NR 7: the caller parks between classification and commit. With a grant or without.
    Reply(bool),
}

const TIMED_ROUTES: [Route; 8] = [
    Route::NotReady(Plain),
    Route::NotReady(Grant),
    Route::NotReady(Call),
    Route::Beside,
    Route::Fault,
    Route::Appeared,
    Route::Reply(false),
    Route::Reply(true),
];

/// One world in which a message is about to be queued by `route`.
struct Scene {
    route: Route,
    form: Form,
    w: Ipc,
    /// Where the receiver sleeps, and its right to.
    cap: CapId,
    reply: Option<Called>,
    b: Buf,
    /// Another endpoint of the receiver, empty.
    other: CapId,
    other_send: CapId,
    lacks: Option<Taken>,
}

/// A page of the receiver that no fork shares.
const AGAIN: Buf = Buf {
    ptr: OTHER_BUF + 256,
    len: 64,
    meta: Some(OTHER_BUF + 512),
};
const DRAIN: Buf = Buf {
    ptr: OTHER_BUF + 1024,
    len: 64,
    meta: None,
};

fn clone_ipc(w: &Ipc) -> Ipc {
    Ipc {
        k: w.k.clone(),
        ep: w.ep,
        recv: w.recv,
        send: w.send,
        grant: w.grant,
        granted: w.granted,
        reply_recv: w.reply_recv,
    }
}

fn scene(route: Route, form: Form) -> Scene {
    let (w, reply) = match route {
        Route::Reply(_) => {
            let c = called();
            (clone_ipc(&c.w), Some(c))
        }
        _ => (quiet_world(), None),
    };
    let (other_send, other) = w.k.with(|s| {
        let (_, send, recv) = s.create_endpoint(4).expect("another endpoint");
        (send, recv)
    });
    let cap = reply.as_ref().map_or(w.recv, |c| c.reply_recv);
    let len = if route == Route::Beside { 8 } else { 80 };
    let b = buffers(Layout::TwoPages, form.v2(), len);
    let mut lacks = None;
    if !matches!(route, Route::Appeared | Route::Reply(_)) {
        park_on(&w, form, cap, b);
    }
    if matches!(route, Route::NotReady(_) | Route::Fault) {
        fork_sharing(&w, &ALL);
        make_private(&w.k, OTHER_BUF);
        lacks = Some(take(&w.k, Out::Frames, 0));
    }
    Scene {
        route,
        form,
        w,
        cap,
        reply,
        b,
        other,
        other_send,
        lacks,
    }
}

/// The endpoint a capability of the receiver names.
fn endpoint_of(k: &K, cap: CapId) -> usize {
    match held(k, SLEEPER, cap.0).expect("held").object {
        CapObject::Endpoint { index, .. } => index,
        other => panic!("{other:?}"),
    }
}

/// `f` as the CPU `from`, inside a syscall of another CPU. That one goes on afterwards.
fn meanwhile(k: &K, back_to: CpuId, f: impl FnOnce()) {
    f();
    k.with(|s| s.set_current_cpu(back_to)).expect("online");
    crate::kernel::syscall_split::parked_routes::open(true);
}

impl Scene {
    fn bytes(&self) -> Vec<u8> {
        data(9, if self.route == Route::Beside { 8 } else { 24 })
    }

    /// The CPU that queues the message.
    fn cpu(&self) -> CpuId {
        match self.route {
            Route::Beside | Route::Fault => CPU2,
            _ => CPU1,
        }
    }

    /// Queue the message, with `act` run once at `site`. The sender is told it was accepted.
    fn go(&self, site: &'static str, act: impl FnOnce() + 'static) {
        let (w, k) = (&self.w, self.w.k.clone());
        let (form, cap, b) = (self.form, self.cap, self.b);
        let parks = move |k: &K| {
            meanwhile(k, CPU1, || {
                let mut f = frame(form.nr(), cap, b);
                trap(k, CPU3, &mut f).expect("the park");
                assert!(asleep(k, SLEEPER), "{:?}", f.error_code());
            });
        };
        let accepted = (Ok(()), None);
        match self.route {
            Route::NotReady(kind) => {
                race_hook::arm(site, act);
                let r = send_now(w, S1, kind, &self.bytes());
                assert_eq!(r, accepted, "{:?}: the sender", self.route);
            }
            Route::Legacy => {
                race_hook::arm(site, act);
                assert_eq!(send_now(w, S1, Plain, &self.bytes()), accepted);
            }
            Route::Beside => {
                let (inner, told) = (clone_ipc(w), Arc::new(Mutex::new(None)));
                let (bytes, answer) = (self.bytes(), told.clone());
                race_hook::arm("receive_claimed", move || {
                    let k = inner.k.clone();
                    meanwhile(&k, CPU1, || {
                        *answer.lock().unwrap() = Some(send_now(&inner, S2, Plain, &bytes));
                    });
                    race_hook::arm(site, act);
                });
                // Too long for the buffer: the sender's error, and the receive goes back.
                let (_, error) = send_now(w, S1, Plain, &data(4, 24));
                assert_eq!(error, Some(SyscallError::InvalidArgs.code()));
                assert_eq!(*told.lock().unwrap(), Some(accepted), "the second sender");
            }
            Route::Fault => {
                race_hook::arm(site, act);
                let got = report_fault(w, cap);
                assert!(
                    matches!(got, FaultReportOutcome::Buffered { .. }),
                    "{got:?}"
                );
            }
            Route::Appeared => {
                race_hook::arm("call_before_publication", move || {
                    parks(&k);
                    race_hook::arm(site, act);
                });
                assert_eq!(send_now(w, S1, Call, &self.bytes()), accepted);
            }
            Route::Reply(grant) => {
                race_hook::arm("reply_before_commit", move || {
                    parks(&k);
                    race_hook::arm(site, act);
                });
                let c = self.reply.as_ref().expect("a call");
                assert_eq!(reply_and_drain(c, &self.bytes(), grant), accepted);
            }
        }
        race_hook::arm("nowhere", || {});
    }

    /// The receiver runs, asks again and has the message, once, from the front of the queue.
    fn gets_it(&self, why: &str) {
        let k = &self.w.k;
        let got = recv_on(k, CPU3, Nr::Probe, self.cap, DRAIN)
            .unwrap_or_else(|e| panic!("{why}: the queued message is gone: error {e}"));
        let bytes = bytes_in(k, asid_of(k, SLEEPER), DRAIN.ptr, got.1);
        if self.route != Route::Fault {
            assert!(
                bytes.ends_with(&self.bytes()),
                "{why}: the message: {bytes:?}"
            );
        }
        let kind = match self.route {
            Route::NotReady(kind) => kind,
            Route::Appeared => Call,
            Route::Reply(true) => Grant,
            _ => Plain,
        };
        match kind {
            Plain => assert_eq!(got.2 as u64, NO_CAP, "{why}"),
            Grant => assert_eq!(
                held(k, SLEEPER, got.2 as u64).expect("held").object,
                self.w.granted[0],
                "{why}"
            ),
            Call => assert!(
                matches!(
                    held(k, SLEEPER, got.2 as u64).expect("held").object,
                    CapObject::Reply { .. }
                ),
                "{why}"
            ),
        }
        assert_eq!(
            recv_on(k, CPU3, Nr::Probe, self.cap, DRAIN),
            Err(WOULD_BLOCK),
            "{why}: once"
        );
        self.one_shot_is_spent(why);
    }

    /// NR 7 accepted the answer: the same authority is not good for another.
    fn one_shot_is_spent(&self, why: &str) {
        if let Some(c) = &self.reply {
            let (_, error) = reply_now(c, b"twice", false);
            assert!(error.is_some(), "{why}: a second use of the reply");
        }
    }
}

fn report_fault(w: &Ipc, cap: CapId) -> FaultReportOutcome {
    let endpoint_idx = endpoint_of(&w.k, cap);
    let fault = crate::kernel::trap::FaultInfo {
        addr: VirtAddr(0x5000),
        access: crate::kernel::trap::FaultAccess::Write,
        origin: crate::kernel::trap::FaultOrigin::User,
    };
    let snapshot = TerminalFaultPolicySnapshot {
        tid: S2,
        asid: Some(asid_of(&w.k, S2)),
        status: status(&w.k, S2).expect("there"),
        policy: FaultPolicy::KillTask,
        target: Some(FaultReportTarget {
            endpoint_idx,
            generation: w
                .k
                .with(|s| s.with_ipc_state(|i| i.endpoint_generations[endpoint_idx])),
            via_fault_handler: true,
            waiters_before: 1,
            queued_before: 0,
        }),
    };
    w.k.with(|s| s.set_current_cpu(CPU2)).expect("online");
    w.k.deliver_fault_report_split(CPU2, S2, fault, &snapshot)
}

// ── What must hold ───────────────────────────────────────────────────────────────────────────

/// Everything a wake can touch, of the receiver and of the endpoint it sleeps on.
fn picture(k: &K, ep: usize) -> String {
    let tcb = k.with_task_tcbs_split_mut(|tcbs| {
        let t = tcbs.iter().flatten().find(|t| t.tid.0 == SLEEPER);
        let t = t.expect("there");
        std::format!(
            "{:?} gen={} claimed={:?} deadline={:?} fired={} token={} state={:?} pending={:?} regs={:?}",
            t.status,
            t.blocked_recv_generation,
            t.claimed_recv_generation,
            t.ipc_timeout_deadline,
            t.ipc_timeout_fired,
            t.reply_timeout_token.is_some(),
            t.blocked_recv_state,
            t.pending_syscall_completion,
            t.user_context.user_gprs,
        )
    });
    let record = k.with_ipc_split_mut(|ipc| std::format!("{:?}", ipc.endpoint_waiter_record(ep)));
    std::format!("{tcb} waiter={record}")
}

fn member(k: &K) -> bool {
    k.receiver_has_scheduler_membership_split_read(SLEEPER)
}

/// No promised place is left over, on any CPU at any level.
fn no_promises(k: &K, why: &str) {
    for cpu in 0..4u8 {
        for level in 0..32 {
            let Some(p) = crate::kernel::scheduler::TaskPriority::from_level(level) else {
                continue;
            };
            let n = k.with_cpu_sched_split(CpuId(cpu), |c| c.reserved_user_slots(p));
            assert_eq!(n.unwrap_or(0), 0, "{why}: cpu={cpu} level={level}");
        }
    }
}

/// How often the receiver is in CPU 3's queue.
fn entries(k: &K) -> usize {
    k.with_cpu_sched_split(CPU3, |c| {
        let mut n = 0;
        c.for_each_queued(|_, tid| n += usize::from(tid.0 == SLEEPER));
        n
    })
    .expect("online")
}

// ── Q1: the wake of one wait ─────────────────────────────────────────────────────────────────

/// Where the receiver goes to sleep next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// On the other endpoint, without a deadline.
    Elsewhere,
    /// On the other endpoint, with one.
    ElsewhereTimed,
    /// On the same endpoint, once the message is taken.
    Here,
}

/// The deadline of the receive is due while the wake is under way: `collected` before the message
/// was sent, or found due only now. If it wins, the receiver runs, takes the old message and goes
/// to sleep again. Nothing of that second wait is the first wake's.
fn deadline_meets_wake(site: &'static str, collected: bool) {
    run(move || {
        let mut cases = Vec::new();
        for route in TIMED_ROUTES {
            // The receiver of the last three parks inside the route: nothing to collect before.
            let inside = matches!(route, Route::Appeared | Route::Reply(_));
            for form in [Form::Timed, Form::TimedPlain] {
                for next in [Next::Elsewhere, Next::ElsewhereTimed, Next::Here] {
                    if !(inside && collected) {
                        cases.push((route, form, next));
                    }
                }
            }
        }
        let mut wrong = Vec::new();
        for (route, form, next) in cases {
            let why = std::format!("{route:?} {form:?} {next:?} at {site} collected={collected}");
            let s = scene(route, form);
            let k = s.w.k.clone();
            let due = now(&k) + 1000;
            if collected {
                k.collect_due_ipc_timeout_work(due, due, due, CPU0);
            }
            let (cap, other) = (s.cap, s.other);
            let then = if next == Next::Here { cap } else { other };
            let seen = Arc::new(Mutex::new(None));
            let (told, back, reason) = (seen.clone(), s.cpu(), why.clone());
            let inner = k.clone();
            s.go(site, move || {
                let k = inner;
                meanwhile(&k, back, || {
                    if collected {
                        k.drain_recv_timeout_post_work(CPU0, due);
                    } else {
                        expire(&k);
                    }
                    let error = k.with_task_tcbs_split_mut(|tcbs| {
                        let t = tcbs.iter().flatten().find(|t| t.tid.0 == SLEEPER);
                        t.map(|t| t.user_context.user_gprs[2])
                    });
                    if !(status(&k, SLEEPER) == Some(TaskStatus::Runnable)
                        && error == Some(TIMED_OUT))
                    {
                        return;
                    }
                    // The deadline won: a real second dispatch.
                    k.with(|s| {
                        s.set_current_cpu(CPU3).expect("online");
                        assert_eq!(s.dispatch_next_on_cpu(CPU3), Some(SLEEPER), "{reason}");
                    });
                    let first = recv_on(&k, CPU3, Nr::Probe, cap, DRAIN);
                    assert!(first.is_ok(), "{reason}: the old message: {first:?}");
                    let nr = if next == Next::ElsewhereTimed {
                        Nr::Timed
                    } else {
                        Nr::Two
                    };
                    let mut f = frame(nr, then, AGAIN);
                    trap(&k, CPU3, &mut f).expect("the second park");
                    assert!(asleep(&k, SLEEPER), "{reason}: {:?}", f.error_code());
                    *told.lock().unwrap() = Some(picture(&k, endpoint_of(&k, then)));
                });
            });
            let before = seen.lock().unwrap().take();
            // The deadline of a caller belongs to its call, and the accepted reply has settled that.
            assert!(
                before.is_none() || !matches!(route, Route::Reply(_)),
                "{why}: a call that is answered expires"
            );
            match before {
                Some(before) => {
                    let after = picture(&k, endpoint_of(&k, then));
                    if after != before || member(&k) {
                        wrong.push(std::format!(
                            "{why}: queued={} \n  before {before}\n  after  {after}",
                            member(&k)
                        ));
                    }
                }
                None => {
                    // The wake won. One completion, one place, and the message is there.
                    assert_eq!(resumed(&s.w), Err(WOULD_BLOCK), "{why}");
                    expire(&k);
                    assert_eq!(resumed(&s.w), Err(WOULD_BLOCK), "{why}: it stays");
                    runs(&s.w);
                    s.gets_it(&why);
                }
            }
            no_promises(&k, &why);
        }
        assert!(
            wrong.is_empty(),
            "an old wake changed a later wait in {} cases, first {}",
            wrong.len(),
            wrong[0]
        );
    });
}

#[test]
fn q1_a_deadline_before_the_answer() {
    deadline_meets_wake(SEEN, false);
}

#[test]
fn q1_a_deadline_after_the_answer() {
    deadline_meets_wake(PUBLISHED, false);
}

#[test]
fn q1_a_collected_deadline_before_the_answer() {
    deadline_meets_wake(SEEN, true);
}

#[test]
fn q1_a_collected_deadline_after_the_answer() {
    deadline_meets_wake(PUBLISHED, true);
}

/// Control, the other order: the deadline comes when the wake is done, collected before it or not.
#[test]
fn control_q1_the_deadline_comes_after_the_wake() {
    run(|| {
        for route in TIMED_ROUTES {
            for form in [Form::Timed, Form::TimedPlain] {
                let why = std::format!("{route:?} {form:?}");
                let s = scene(route, form);
                let k = s.w.k.clone();
                let due = now(&k) + 1000;
                k.collect_due_ipc_timeout_work(due, due, due, CPU0);
                s.go("nowhere", || {});
                k.drain_recv_timeout_post_work(CPU0, due);
                expire(&k);
                assert_eq!(resumed(&s.w), Err(WOULD_BLOCK), "{why}");
                runs(&s.w);
                s.gets_it(&why);
                no_promises(&k, &why);
            }
        }
    });
}

/// The endpoint is destroyed while the wake is under way, and another takes its place in the table.
/// The receiver sleeps there next. The old wake belongs to neither.
#[test]
fn q1_the_endpoint_is_replaced() {
    run(|| {
        for route in [
            Route::Legacy,
            Route::NotReady(Plain),
            Route::NotReady(Grant),
            Route::Beside,
            Route::Appeared,
        ] {
            for site in [SEEN, PUBLISHED] {
                let why = std::format!("{route:?} at {site}");
                let form = if route == Route::Legacy {
                    Form::TwoPlain
                } else {
                    Form::Timed
                };
                let s = scene(route, form);
                let (k, back, ep, cap) = (s.w.k.clone(), s.cpu(), s.w.ep, s.cap);
                let seen = Arc::new(Mutex::new(None));
                let (told, inner, reason) = (seen.clone(), k.clone(), why.clone());
                s.go(site, move || {
                    let k = inner;
                    meanwhile(&k, back, || {
                        let old = endpoint_of(&k, cap);
                        k.with(|s| s.destroy_endpoint(ep)).expect("destroy");
                        if !member(&k) {
                            // The wake was first, and has not queued it yet.
                            return;
                        }
                        let then = k.with(|s| {
                            s.set_current_cpu(CPU3).expect("online");
                            assert_eq!(s.dispatch_next_on_cpu(CPU3), Some(SLEEPER), "{reason}");
                            let (_, _, recv) = s.create_endpoint(4).expect("another");
                            recv
                        });
                        assert_eq!(endpoint_of(&k, then), old, "{reason}: premise");
                        let mut f = frame(Nr::Two, then, AGAIN);
                        trap(&k, CPU3, &mut f).expect("the second park");
                        assert!(asleep(&k, SLEEPER), "{reason}: {:?}", f.error_code());
                        *told.lock().unwrap() = Some((old, picture(&k, old)));
                    });
                });
                let before = seen.lock().unwrap().take();
                assert_eq!(before.is_some(), site == SEEN, "{why}");
                match before {
                    Some((ep, before)) => {
                        assert_eq!(picture(&k, ep), before, "{why}");
                        assert!(!member(&k), "{why}");
                    }
                    None => {
                        assert_eq!(resumed(&s.w), Err(WOULD_BLOCK), "{why}");
                        assert_eq!(entries(&k), 1, "{why}");
                    }
                }
                no_promises(&k, &why);
            }
        }
    });
}

/// The receiver ends while the wake is under way. It is not queued, and the message stays with the
/// endpoint.
#[test]
fn q1_the_receiver_ends() {
    run(|| {
        for route in TIMED_ROUTES.into_iter().chain([Route::Legacy]) {
            for site in [SEEN, PUBLISHED] {
                let why = std::format!("{route:?} at {site}");
                let form = if route == Route::Legacy {
                    Form::TwoPlain
                } else {
                    Form::Timed
                };
                let s = scene(route, form);
                let (k, back) = (s.w.k.clone(), s.cpu());
                let inner = k.clone();
                s.go(site, move || {
                    meanwhile(&inner, back, || {
                        inner.with(|s| s.exit_task(SLEEPER, 0)).expect("exit");
                    });
                });
                assert!(
                    !matches!(
                        status(&k, SLEEPER),
                        Some(TaskStatus::Runnable | TaskStatus::Running)
                    ),
                    "{why}"
                );
                assert_eq!(entries(&k), 0, "{why}: it does not run again");
                no_promises(&k, &why);
            }
        }
    });
}

/// Another sender comes while the wake is under way. The receiver has not been told anything yet,
/// but the message in the queue is older: nobody delivers past it.
#[test]
fn q1_a_later_message_does_not_pass() {
    run(|| {
        for route in [Route::Legacy, Route::NotReady(Plain), Route::Appeared] {
            for site in [SEEN, PUBLISHED] {
                let why = std::format!("{route:?} at {site}");
                let form = if route == Route::Legacy {
                    Form::TwoPlain
                } else {
                    Form::Timed
                };
                let mut s = scene(route, form);
                let (inner, back) = (clone_ipc(&s.w), s.cpu());
                let told = Arc::new(Mutex::new(None));
                let answer = told.clone();
                s.go(site, move || {
                    let k = inner.k.clone();
                    meanwhile(&k, back, || {
                        *answer.lock().unwrap() = Some(send_now(&inner, S2, Plain, &data(5, 8)));
                    });
                });
                assert_eq!(*told.lock().unwrap(), Some((Ok(()), None)), "{why}");
                if let Some(lacks) = &mut s.lacks {
                    lacks.give(8);
                }
                assert_eq!(resumed(&s.w), Err(WOULD_BLOCK), "{why}");
                assert_eq!(depth(&s.w), 2, "{why}");
                runs(&s.w);
                let k = &s.w.k;
                for want in [s.bytes(), data(5, 8)] {
                    let got = recv_on(k, CPU3, Nr::Probe, s.cap, DRAIN).expect("a message");
                    let bytes = bytes_in(k, asid_of(k, SLEEPER), DRAIN.ptr, got.1);
                    assert!(bytes.ends_with(&want), "{why}: order");
                }
            }
        }
    });
}

// ── Q2: a place in the run queue ─────────────────────────────────────────────────────────────

/// Tasks that are ready to run on the receiver's CPU, at the receiver's level or at others.
struct Crowd {
    k: K,
    next: u64,
}

impl Crowd {
    fn new(k: &K) -> Self {
        Self {
            k: k.clone(),
            next: 1000,
        }
    }

    /// One more ready task on CPU 3 by the production admission. `false`: there is no place.
    fn one(&mut self, level: Option<usize>) -> bool {
        let tid = self.next;
        self.next += 1;
        self.k.with(|s| {
            s.register_task_with_class(tid, TaskClass::App)
                .expect("a task");
            if let Some(level) = level {
                s.with_tcbs_mut(|tcbs| {
                    let t = tcbs.iter_mut().flatten().find(|t| t.tid.0 == tid);
                    t.expect("there").sched_priority =
                        crate::kernel::scheduler::TaskPriority::from_level(level);
                });
            }
            let there = s.enqueue_on_cpu(CPU3, tid);
            if there.is_err() {
                s.exit_task(tid, 0).expect("exit");
            }
            there.is_ok()
        })
    }

    fn fill(&mut self) -> usize {
        let mut n = 0;
        while self.one(None) {
            n += 1;
            assert!(n < 500);
        }
        n
    }

    /// Fill the CPU as a whole with tasks of other levels, evenly.
    fn fill_cpu(&mut self) -> usize {
        let mut n = 0;
        while self.one(Some([20, 21, 22, 23][n % 4])) {
            n += 1;
            assert!(n < 500);
        }
        n
    }
}

/// What a kernel does by itself: ready tasks run and end, and traps scan for due work.
fn time_passes(k: &K, tasks: usize) {
    for _ in 0..tasks {
        match k.with(|s| {
            s.set_current_cpu(CPU3).expect("online");
            s.dispatch_next_on_cpu(CPU3)
        }) {
            Some(SLEEPER) => panic!("the receiver runs already"),
            Some(0) | None => break,
            Some(tid) => {
                k.with(|s| s.exit_task(tid, 0)).expect("exit");
            }
        }
    }
    for _ in 0..32 {
        k.run_due_ipc_timeout_work_at(CPU0, now(k), now(k), now(k));
    }
}

/// The message was accepted and the receiver had no place. Places come free and nobody sends
/// anything: it is queued once, runs, and has the message.
fn it_gets_there(s: &Scene, why: &str) {
    let k = &s.w.k;
    assert!(
        !member(k),
        "{why}: premise: there was no place for the receiver"
    );
    no_promises(k, why);
    // A task that is not ready is not called ready.
    let stranded = status(k, SLEEPER) == Some(TaskStatus::Runnable);
    time_passes(k, 3);
    assert!(
        member(k),
        "{why}: the message was accepted, places are free, and nobody queues its receiver \
         (Runnable without a place: {stranded}; now {:?})",
        status(k, SLEEPER)
    );
    assert_eq!(resumed(&s.w), Err(WOULD_BLOCK), "{why}");
    // It is there once.
    for _ in 0..32 {
        k.run_due_ipc_timeout_work_at(CPU0, now(k), now(k), now(k));
    }
    time_passes_until_it_runs(k);
    assert_eq!(entries(k), 0, "{why}: twice");
    s.gets_it(why);
    no_promises(k, why);
}

/// Legacy NR 2: the queue of its home level is full before anybody sends.
#[test]
fn q2_legacy_receiver_and_a_full_level() {
    run(|| {
        let s = scene(Route::Legacy, Form::TwoPlain);
        assert_eq!(Crowd::new(&s.w.k).fill(), 64);
        s.go("nowhere", || {});
        assert_eq!(depth(&s.w), 1, "accepted");
        it_gets_there(&s, "legacy, level");
    });
}

/// The same with room at its level and none on the CPU.
#[test]
fn q2_legacy_receiver_and_a_full_cpu() {
    run(|| {
        let s = scene(Route::Legacy, Form::TwoPlain);
        assert_eq!(
            Crowd::new(&s.w.k).fill_cpu(),
            crate::kernel::scheduler::MAX_RUN_QUEUE_TOTAL
        );
        s.go("nowhere", || {});
        assert_eq!(depth(&s.w), 1, "accepted");
        it_gets_there(&s, "legacy, CPU");
    });
}

/// The delivery had a place, was refused, and gave it up. Somebody else has it when the receiver
/// needs it for the queued message.
#[test]
fn q2_the_released_place_is_taken() {
    run(|| {
        for route in [
            Route::NotReady(Plain),
            Route::NotReady(Grant),
            Route::NotReady(Call),
            Route::Beside,
            Route::Fault,
        ] {
            for form in SAVED {
                let why = std::format!("{route:?} {form:?}");
                let s = scene(route, form);
                // All places but one. The delivery is promised that one.
                let mut crowd = Crowd::new(&s.w.k);
                for _ in 0..63 {
                    assert!(crowd.one(None));
                }
                s.go("parked_refused", move || {
                    assert!(crowd.one(None), "the last place, for somebody else");
                });
                it_gets_there(&s, &why);
            }
        }
    });
}

/// NR 6 and NR 7 find a receiver that parked in between, and its queue is full.
#[test]
fn q2_a_receiver_that_appeared_and_a_full_level() {
    run(|| {
        for route in [Route::Appeared, Route::Reply(false), Route::Reply(true)] {
            for form in [Form::Two, Form::Timed, Form::TimedPlain, Form::TwoPlain] {
                let why = std::format!("{route:?} {form:?}");
                let s = scene(route, form);
                Crowd::new(&s.w.k).fill();
                s.go("nowhere", || {});
                it_gets_there(&s, &why);
            }
        }
    });
}

/// While the receiver waits for a place, its deadline passes. The wait ends once, by either.
#[test]
fn q2_a_deadline_while_there_is_no_place() {
    run(|| {
        for route in [Route::NotReady(Plain), Route::Appeared, Route::Reply(false)] {
            let why = std::format!("{route:?}");
            let s = scene(route, Form::Timed);
            let k = s.w.k.clone();
            let mut crowd = Crowd::new(&k);
            for _ in 0..63 {
                assert!(crowd.one(None));
            }
            if let Route::NotReady(_) = route {
                s.go("parked_refused", move || assert!(crowd.one(None)));
            } else {
                assert!(crowd.one(None));
                s.go("nowhere", || {});
            }
            assert!(!member(&k), "{why}: premise");
            expire(&k);
            assert!(!member(&k), "{why}: still no place");
            time_passes(&k, 3);
            for _ in 0..8 {
                expire(&k);
            }
            assert!(member(&k), "{why}: nobody queues the receiver");
            let end = resumed(&s.w);
            // An accepted reply has settled the call, and with it the deadline of the caller.
            let settled = matches!(route, Route::Reply(_));
            assert!(
                end == Err(WOULD_BLOCK) || !settled && end == Err(TIMED_OUT),
                "{why}: {end:?}"
            );
            if settled {
                let winners = k.with_ipc_split_mut(|ipc| {
                    ipc.reply_terminal_ownership
                        .iter()
                        .filter_map(|cell| cell.committed_winner())
                        .collect::<std::vec::Vec<_>>()
                });
                assert!(
                    winners
                        .iter()
                        .all(|w| *w == crate::kernel::terminal_ownership::TerminalClaimant::Reply),
                    "{why}: neither its deadline nor its server's death can end it: {winners:?}"
                );
            }
            no_promises(&k, &why);
        }
    });
}

/// While the receiver waits for a place, it is still the receiver of that message: later messages
/// queue behind it, and somebody else may take it. Then the receiver is told to receive again all
/// the same, once, and finds nothing.
#[test]
fn q2_others_while_there_is_no_place() {
    run(|| {
        for taken in [false, true] {
            let s = scene(Route::Legacy, Form::TwoPlain);
            let k = s.w.k.clone();
            Crowd::new(&k).fill();
            s.go("nowhere", || {});
            assert_eq!(
                send_now(&s.w, S2, Plain, &data(5, 8)),
                (Ok(()), None),
                "a second message"
            );
            assert_eq!(depth(&s.w), 2);
            if taken {
                // Task 0 of the same process takes both.
                for _ in 0..2 {
                    assert!(recv(&s.w, Nr::Probe, buffers(Layout::TwoPages, false, 64)).is_ok());
                }
            }
            time_passes(&k, 3);
            assert!(member(&k), "taken={taken}: nobody queues the receiver");
            assert_eq!(resumed(&s.w), Err(WOULD_BLOCK), "taken={taken}");
            time_passes_until_it_runs(&k);
            for want in [s.bytes(), data(5, 8)] {
                match recv_on(&k, CPU3, Nr::Probe, s.cap, DRAIN) {
                    Ok(got) if !taken => {
                        let bytes = bytes_in(&k, asid_of(&k, SLEEPER), DRAIN.ptr, got.1);
                        assert!(bytes.ends_with(&want), "order");
                    }
                    Err(WOULD_BLOCK) if taken => {}
                    other => panic!("taken={taken}: {other:?}"),
                }
            }
        }
    });
}

fn time_passes_until_it_runs(k: &K) {
    loop {
        let next = k.with(|s| {
            s.set_current_cpu(CPU3).expect("online");
            s.dispatch_next_on_cpu(CPU3)
        });
        match next {
            Some(SLEEPER) => return,
            Some(tid) if tid != 0 => {
                k.with(|s| s.exit_task(tid, 0)).expect("exit");
            }
            other => panic!("the receiver never runs: {other:?}"),
        }
    }
}

/// The receiver ends, or its endpoint does, while it waits for a place. Nothing is left that would
/// wake a later thread or a later wait.
#[test]
fn q2_an_end_while_there_is_no_place() {
    run(|| {
        for destroy in [false, true] {
            let s = scene(Route::Legacy, Form::TwoPlain);
            let k = s.w.k.clone();
            Crowd::new(&k).fill();
            s.go("nowhere", || {});
            assert!(!member(&k), "premise");
            if destroy {
                time_passes(&k, 3);
                k.with(|x| x.destroy_endpoint(s.w.ep)).expect("destroy");
                time_passes(&k, 3);
                assert!(member(&k), "the end of the endpoint wakes its receiver");
            } else {
                k.with(|x| x.exit_task(SLEEPER, 0)).expect("exit");
                time_passes(&k, 3);
                assert_eq!(entries(&k), 0);
            }
            no_promises(&k, "the end");
        }
    });
}

/// Control: a send that cannot place its receiver and has not been accepted changes nothing, and
/// the reply authority is good for the next try.
#[test]
fn control_q2_a_reply_that_is_not_accepted_can_be_sent_again() {
    run(|| {
        for form in ACKNOWLEDGED {
            for grant in [false, true] {
                let why = std::format!("{form:?} grant={grant}");
                let c = called();
                let b = buffers(Layout::TwoPages, true, 24);
                park_on(&c.w, form, c.reply_recv, b);
                let mut crowd = Crowd::new(&c.w.k);
                crowd.fill();
                let bytes = data(9, 24);
                let (r, error) = reply_and_drain(&c, &bytes, grant);
                assert_eq!(r, Ok(()), "{why}");
                if error.is_some() {
                    std::println!("REFUSED reply {why}: {error:?}");
                    assert!(asleep(&c.w.k, SLEEPER), "{why}: the wait goes on");
                    assert!(!member(&c.w.k), "{why}");
                    time_passes(&c.w.k, 3);
                    assert_eq!(reply_and_drain(&c, &bytes, grant), (Ok(()), None), "{why}");
                    answered(&c, form, b, &bytes, grant, None, &why);
                } else {
                    time_passes(&c.w.k, 3);
                    assert!(
                        member(&c.w.k),
                        "{why}: accepted, and nobody queues the caller"
                    );
                }
                no_promises(&c.w.k, &why);
            }
        }
    });
}

/// Control: the same for a request and for a send.
#[test]
fn control_q2_a_request_that_is_not_accepted_can_be_sent_again() {
    run(|| {
        for form in SAVED {
            for kind in [Plain, Grant, Call] {
                let why = std::format!("{form:?} {kind:?}");
                let w = quiet_world();
                let b = buffers(Layout::TwoPages, form.v2(), 24);
                park(&w, form, b);
                Crowd::new(&w.k).fill();
                let m = sent(S1, kind, &data(9, 24));
                let (r, error) = send_now(&w, S1, kind, &m.data);
                assert_eq!(r, Ok(()), "{why}");
                if error.is_some() {
                    std::println!("REFUSED send {why}: {error:?}");
                    assert!(asleep(&w.k, SLEEPER), "{why}: the wait goes on");
                    assert!(!member(&w.k), "{why}");
                    assert_eq!(depth(&w), 0, "{why}");
                    no_envelope_of(&w, S1);
                    time_passes(&w.k, 3);
                    assert_eq!(send_now(&w, S1, kind, &m.data), (Ok(()), None), "{why}");
                    got_it(&w, form, b, resumed(&w), &m);
                } else {
                    time_passes(&w.k, 3);
                    assert!(
                        member(&w.k),
                        "{why}: accepted, and nobody queues the receiver"
                    );
                }
                no_promises(&w.k, &why);
            }
        }
    });
}

/// The kernel's report that a transfer was revoked is queued beside a sleeping supervisor. It is
/// told to receive again, whatever form its receive has, and a delivery that holds the receive
/// keeps it.
#[test]
fn a_revoke_report_wakes_its_receiver_with_an_answer() {
    run(|| {
        for form in [Form::TwoPlain, Form::Two, Form::Timed, Form::TimedPlain] {
            for claimed in [false, true] {
                if claimed && form == Form::TwoPlain {
                    continue;
                }
                let why = std::format!("{form:?} claimed={claimed}");
                let w = quiet_world();
                w.k.with(|s| s.set_supervisor_endpoint_for_task(RECEIVER, w.recv))
                    .expect("the supervisor");
                let b = buffers(Layout::TwoPages, form.v2(), 24);
                park(&w, form, b);
                let k = w.k.clone();
                let report = move || {
                    k.report_transfer_revoke_to_supervisor_split(RECEIVER, 7, 0x1000, 0x1000)
                        .expect("the report");
                };
                if claimed {
                    race_hook::arm("receive_claimed", report);
                    let m = sent(S1, Plain, &data(6, 24));
                    assert_eq!(send_now(&w, S1, Plain, &m.data), (Ok(()), None), "{why}");
                    got_it(&w, form, b, resumed(&w), &m);
                } else {
                    report();
                    assert_eq!(resumed(&w), Err(WOULD_BLOCK), "{why}");
                }
                assert_eq!(depth(&w), 1, "{why}: the report");
            }
        }
    });
}

// ── V1: the page of another writer ───────────────────────────────────────────────────────────

/// CPU 3 as a translation cache. It read the page before the fork's other half was split off.
struct Cache(Cell<Option<u64>>);

/// The receiver's other thread makes the page of the output private. Its new mapping is there; the
/// CPU that ran the receiver has not been asked yet, or was asked and has not answered. A message
/// is delivered through the new mapping and the receiver is dispatched on that CPU, whose root is
/// still loaded. What it reads is the message.
#[test]
fn v1_a_page_whose_invalidation_is_under_way() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum When {
        /// The writer has all its answers.
        Acknowledged,
        /// The mapping is there and nobody was asked.
        Installed,
        /// Asked; the answer comes after the receiver's dispatch (slow, or behind another request).
        Delayed,
        /// Asked; the answer never comes, and the writer does not know it yet.
        Silent,
        /// The writer gave up waiting before the message was sent.
        GivenUp,
    }
    run(|| {
        let mut stale = Vec::new();
        for when in [
            When::Acknowledged,
            When::Installed,
            When::Delayed,
            When::Silent,
            When::GivenUp,
        ] {
            let w = quiet_world();
            let k = w.k.clone();
            let b = Buf {
                ptr: P + 64,
                len: 24,
                meta: None,
            };
            let asid = asid_of(&k, SLEEPER);
            for cpu in 0..4 {
                let _ = crate::arch::hal::take_unacknowledged(CpuId(cpu));
            }
            park(&w, Form::TimedPlain, b);
            fork_sharing(&w, &ALL);
            // Another thread of the process went on running there: the root is loaded.
            crate::arch::hal::note_address_space_activated(CPU3, asid);
            for cpu in 0..4 {
                let _ = crate::arch::hal::take_unacknowledged(CpuId(cpu));
            }
            let frame_now = {
                let k = k.clone();
                move || {
                    k.with_vm_then_memory_split_mut(|vm, _| {
                        let space = vm.get(asid).expect("space");
                        space.resolve(VirtAddr(P as u64)).expect("mapped").phys.0
                    })
                }
            };
            let cache = Rc::new(Cache(Cell::new(Some(frame_now()))));
            let m = sent(S1, Plain, &data(12, 24));
            // The send, the dispatch and the read, wherever the schedule puts them.
            let read = Rc::new(RefCell::new(None));
            let act = {
                let (w, m, cache, read) = (clone_ipc(&w), m.clone(), cache.clone(), read.clone());
                let frame_now = frame_now.clone();
                Rc::new(move || {
                    if read.borrow().is_some() {
                        return;
                    }
                    assert_eq!(send_now(&w, S1, Plain, &m.data), (Ok(()), None));
                    assert!(resumed(&w).is_ok(), "{when:?}: delivered");
                    runs(&w);
                    if !crate::arch::hal::may_keep_root(CPU3, asid) {
                        cache.0.set(None);
                    }
                    let frame = cache.0.get().unwrap_or_else(&frame_now);
                    let bytes = w.k.with_vm_then_memory_split_mut(|_, memory| {
                        (0..24u64)
                            .map(|i| {
                                let at = frame + 64 + i;
                                let own = memory.user_memory.get(&(asid.0, at));
                                own.copied().unwrap_or(0)
                            })
                            .collect::<Vec<u8>>()
                    });
                    *read.borrow_mut() = Some(bytes);
                    w.k.with(|s| s.set_current_cpu(CPU0)).expect("online");
                })
            };
            let page_asked = Rc::new(Cell::new(false));
            let installed = Rc::new(Cell::new(false));
            {
                let (cache, asked) = (cache.clone(), page_asked.clone());
                let there = installed.clone();
                let ask = act.clone();
                cow_hook::answer_with(Some(Rc::new(move |targets, of, va| {
                    if of != asid || va != P as u64 || !there.get() {
                        return true;
                    }
                    if targets & 1 << 3 != 0 {
                        asked.set(true);
                    }
                    match when {
                        When::Delayed | When::Silent => ask(),
                        _ => {}
                    }
                    if matches!(when, When::Silent | When::GivenUp) {
                        return false;
                    }
                    cache.0.set(None);
                    true
                })));
                let (act, there) = (act.clone(), installed.clone());
                cow_hook::arm(Box::new(move |step| {
                    if step == Step::Installed && !there.replace(true) && when == When::Installed {
                        act();
                    }
                }));
            }
            let page = super::super::super::CowPage {
                cpu: CPU0,
                tid: RECEIVER,
                asid,
                page: VirtAddr(P as u64),
                parked: None,
            };
            let _ = k.cow_private_copy_split(page, true);
            cow_hook::disarm();
            assert!(page_asked.get(), "{when:?}: premise: CPU 3 is asked");
            act();
            every_cpu_answers();
            let read = read.borrow().clone().expect("the read");
            if read != m.data {
                stale.push(when);
            }
            // The next dispatch owes nothing.
            let _ = crate::arch::hal::take_unacknowledged(CPU3);
            assert!(
                crate::arch::hal::may_keep_root(CPU3, asid),
                "{when:?}: nothing is left over"
            );
        }
        assert!(
            stale.is_empty(),
            "the receiver was told that its message is there and read the old page: {stale:?}"
        );
    });
}
