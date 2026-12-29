// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-COPYOUT3 — a delivery that meets something else on its way: no resources, no answer from a
//! CPU, another owner of the page, another sender, the end of the receiver or of the endpoint.

use super::*;
use crate::kernel::boot::clock_copyout_tests::bytes_in;

const STEPS: [Step; 5] = [
    Step::BeforeWrite,
    Step::Observed,
    Step::BeforeCopy,
    Step::BeforeInstall,
    Step::Installed,
];

/// `from` sends while `act` runs once at `step`.
fn send_with(
    w: &Ipc,
    from: u64,
    kind: Kind,
    data: &[u8],
    step: Step,
    act: impl FnMut(&K) + 'static,
) -> Option<usize> {
    let (k, mut act) = (w.k.clone(), once(step, act));
    cow_hook::arm(Box::new(move |s| act(&k, s)));
    let (trapped, error) = send_now(w, from, kind, data);
    cow_hook::disarm();
    assert_eq!(trapped, Ok(()));
    error
}

fn untouched_sleeper(w: &Ipc, why: &str) {
    same_bytes(&window_of(&w.k, asid_of(&w.k, SLEEPER)), &untouched(), why);
}

/// The receiver's output cannot be prepared now: frames, objects or slots, at the first page or
/// at the second; a CPU that does not answer before the copy, or after the page is there; a fork
/// in every round. No byte is written. The message is on the queue, once, and the sender is told
/// it was accepted. The receiver is told to receive again, and then has it.
#[test]
fn a_receiver_that_is_not_ready_finds_the_message_on_the_queue() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Why {
        Lacks(Out, usize),
        NoAnswer(usize),
        /// One request is not answered, every other one is.
        Silent(usize),
        Forks,
    }
    run(|| {
        let mut cases = Vec::new();
        for form in SAVED {
            for kind in [Plain, Grant, Call] {
                for why in [
                    Why::Lacks(Out::Frames, 0),
                    Why::Lacks(Out::Frames, 1),
                    Why::Lacks(Out::Slots, 0),
                    Why::Lacks(Out::Slots, 1),
                    Why::Lacks(Out::Objects, 0),
                    Why::Lacks(Out::Objects, 1),
                    Why::NoAnswer(0),
                    Why::NoAnswer(1),
                    Why::NoAnswer(2),
                    Why::Forks,
                ] {
                    cases.push((form, kind, why));
                }
                // Each page asks twice: before its copy and after its install. The payload is in
                // two pages, the metadata in the second of them and a third.
                for n in 0..if form.v2() { 6 } else { 4 } {
                    cases.push((form, kind, Why::Silent(n)));
                }
            }
        }
        each(cases, |(form, kind, why)| {
            let w = quiet_world();
            let b = buffers(Layout::BothCross, form.v2(), 80);
            park(&w, form, b);
            fork_sharing(&w, if why == Why::Forks { &ALL[1..] } else { &ALL });
            let mut taken = match why {
                Why::Lacks(out, leave) => Some(take(&w.k, out, leave)),
                _ => None,
            };
            if let Why::NoAnswer(first) = why {
                let asked = Cell::new(0);
                cow_hook::answer_with(Some(Rc::new(move |_, _, _| {
                    asked.set(asked.get() + 1);
                    asked.get() <= first
                })));
            }
            let asked = Rc::new(Cell::new(0));
            if let Why::Silent(n) = why {
                let asked = asked.clone();
                cow_hook::answer_with(Some(Rc::new(move |_, _, _| {
                    asked.set(asked.get() + 1);
                    asked.get() != n + 1
                })));
            }
            let k = w.k.clone();
            cow_hook::arm(Box::new(move |step| {
                if why == Why::Forks && step == Step::BeforeInstall {
                    k.rollback_cow_clone_split(&clone_of(&k));
                }
            }));
            let m = sent(S1, kind, &data(12, 80));
            let r = send_now(&w, S1, kind, &m.data);
            cow_hook::disarm();
            assert_eq!(r, (Ok(()), None), "the sender");
            // A direct call goes on by the ordinary route, and that one delivers: it asks again
            // for what is left, and this time every CPU answers.
            if let (Why::Silent(n), Call, true) = (why, kind, form.v2()) {
                assert_eq!(asked.get() > n + 1, n < 5, "the ordinary route goes on");
                assert_eq!(depth(&w), 0, "delivered, not queued");
                got_it(&w, form, b, resumed(&w), &m);
                every_cpu_answers();
                return;
            }
            untouched_sleeper(&w, "nothing is written");
            assert_eq!(depth(&w), 1, "the message is there once");
            assert_eq!(resumed(&w), Err(WOULD_BLOCK), "receive again");
            if let Why::Silent(n) = why {
                assert_eq!(asked.get(), n + 1, "nothing is asked after the silence");
            }
            if matches!(why, Why::NoAnswer(1)) {
                // The page is writable already: nobody has to be asked about it again.
                let writable = |va: usize| page(&w.k, SLEEPER, va).expect("mapped").flags.write;
                assert!(ALL.into_iter().filter(|va| writable(*va)).count() == 1);
            }
            every_cpu_answers();
            if let Some(taken) = &mut taken {
                taken.give(8);
            }
            delivered(&w, SLEEPER, b, again(&w, form, b), &m);
            assert_eq!(depth(&w), 0);
        });
    });
}

/// The same for a reply. The one-shot is spent once, and the caller finds its answer.
#[test]
fn a_caller_that_is_not_ready_finds_the_reply_on_the_queue() {
    run(|| {
        for form in ACKNOWLEDGED {
            for grant in [false, true] {
                for out in [Out::Frames, Out::Objects] {
                    let why = std::format!("{form:?} grant={grant} {out:?}");
                    let c = called();
                    let b = buffers(Layout::TwoPages, true, 24);
                    park_on(&c.w, form, c.reply_recv, b);
                    fork_sharing(&c.w, &ALL);
                    let taken = take(&c.w.k, out, 0);
                    let bytes = data(9, 24);
                    let r = reply_and_drain(&c, &bytes, grant);
                    assert_eq!(r, (Ok(()), None), "{why}");
                    untouched_sleeper(&c.w, &why);
                    assert_eq!(resumed(&c.w), Err(WOULD_BLOCK), "{why}");
                    drop(taken);
                    assert!(reply_now(&c, b"twice", false).1.is_some(), "{why}: once");
                    runs(&c.w);
                    let got = recv_on(&c.w.k, CPU3, Nr::Timed, c.reply_recv, b);
                    let got = got.unwrap_or_else(|e| panic!("{why}: {e}"));
                    let asid = asid_of(&c.w.k, SLEEPER);
                    assert_eq!(bytes_in(&c.w.k, asid, b.ptr, 24), bytes, "{why}");
                    let cap = cap_reported(&c.w, form, b, got);
                    if grant {
                        let held = held(&c.w.k, SLEEPER, cap).expect("held");
                        assert_eq!(held.object, c.w.granted[0], "{why}");
                    }
                }
            }
        }
    });
}

/// One slot is free. With the output writable the capability takes it. With a page to prepare
/// first, the page does not.
#[test]
fn the_last_slot_is_the_capabilitys() {
    run(|| {
        for form in SAVED {
            for kind in [Grant, Call] {
                for shared in [false, true] {
                    let why = std::format!("{form:?} {kind:?} shared={shared}");
                    let w = quiet_world();
                    let b = buffers(Layout::TwoPages, form.v2(), 24);
                    park(&w, form, b);
                    if shared {
                        fork_sharing(&w, &ALL);
                    }
                    let mut taken = take(&w.k, Out::Slots, 1);
                    let m = sent(S1, kind, &data(7, 24));
                    assert_eq!(send_now(&w, S1, kind, &m.data), (Ok(()), None), "{why}");
                    if !shared {
                        got_it(&w, form, b, resumed(&w), &m);
                        continue;
                    }
                    assert_eq!(resumed(&w), Err(WOULD_BLOCK), "{why}");
                    assert!(cow(&w.k, SLEEPER, b.ptr), "{why}: no page took the slot");
                    taken.give(4);
                    delivered(&w, SLEEPER, b, again(&w, form, b), &m);
                }
            }
        }
    });
}

/// Where the outputs lie and what they need, for each form and kind: straddling pages, one page,
/// no payload, a payload over the metadata.
#[test]
fn every_layout_arrives_whole() {
    run(|| {
        let mut cases = Vec::new();
        for form in SAVED {
            for kind in [Plain, Grant, Call] {
                for layout in LAYOUTS {
                    for shared in [false, true] {
                        cases.push((form, kind, layout, shared));
                    }
                }
            }
        }
        each(cases, |(form, kind, layout, shared)| {
            let w = quiet_world();
            let b = buffers(layout, form.v2(), 80);
            park(&w, form, b);
            if shared {
                fork_sharing(&w, &ALL);
            }
            let m = sent(S1, kind, &data(3, 80));
            assert_eq!(send_now(&w, S1, kind, &m.data), (Ok(()), None));
            got_it(&w, form, b, resumed(&w), &m);
            // Two copies at most, and only of pages that are written.
            for va in ALL {
                let written = pages(b.ptr, 80).contains(&va)
                    || b.meta.is_some_and(|m| pages(m, 40).contains(&va));
                assert_eq!(
                    cow(&w.k, SLEEPER, va),
                    shared && !written,
                    "a page nobody writes stays shared: {va:x}"
                );
            }
        });
    });
}

/// Metadata over payload: a delivery into a sleeper has always written the metadata last.
#[test]
fn the_metadata_wins_where_the_outputs_overlap() {
    run(|| {
        for shared in [false, true] {
            let w = quiet_world();
            let b = Buf {
                ptr: P + PG - 30,
                len: 80,
                meta: Some(P + PG - 20),
            };
            park(&w, Form::Two, b);
            if shared {
                fork_sharing(&w, &ALL);
            }
            let m = sent(S1, Plain, &data(3, 80));
            assert_eq!(send_now(&w, S1, Plain, &m.data), (Ok(()), None));
            assert_eq!(resumed(&w), Ok((0, 0, 0)));
            let mut meta = meta_of(&m, NO_CAP);
            meta[..8].fill(0);
            meta[10..12].fill(0);
            let mut want = untouched();
            put(&mut want, b.ptr, &m.data);
            put(&mut want, P + PG - 20, &meta);
            same_bytes(
                &window_of(&w.k, asid_of(&w.k, SLEEPER)),
                &want,
                "the overlap",
            );
        }
    });
}

/// An empty message into a payload pointer that names nothing.
#[test]
fn an_empty_message_needs_no_payload_buffer() {
    run(|| {
        for form in SAVED {
            for ptr in [0, 0x50_0000, 0xFFFF_8000_0000_0000] {
                let w = quiet_world();
                let b = Buf {
                    ptr,
                    len: 0,
                    meta: form.v2().then_some(P + 64),
                };
                park(&w, form, b);
                fork_sharing(&w, &ALL);
                assert_eq!(send_now(&w, S1, Plain, &[]), (Ok(()), None), "{ptr:x}");
                let got = resumed(&w).expect("the empty message");
                if !form.v2() {
                    assert_eq!(got, (S1 as usize, 0, NO_CAP as usize));
                }
            }
        }
    });
}

/// A destination that is none, or too small: the sender's error, as ever, and the receive is as
/// it was. The next message arrives.
#[test]
fn a_bad_destination_is_the_senders_error() {
    run(|| {
        for form in SAVED {
            for kind in [Plain, Grant] {
                for (len, gone, want) in [
                    (8, false, SyscallError::InvalidArgs),
                    (24, true, SyscallError::PageFault),
                ] {
                    let why = std::format!("{form:?} {kind:?} len={len} gone={gone}");
                    let w = quiet_world();
                    let b = buffers(Layout::TwoPages, form.v2(), len);
                    park(&w, form, b);
                    fork_sharing(&w, &ALL);
                    let at = b.ptr & !(PG - 1);
                    if gone {
                        unmap(&w.k, at);
                    }
                    let (trapped, error) = send_now(&w, S1, kind, &data(4, 24));
                    assert_eq!((trapped, error), (Ok(()), Some(want.code())), "{why}");
                    assert!(asleep(&w.k, SLEEPER), "{why}");
                    assert_eq!(depth(&w), 0, "{why}");
                    no_envelope_of(&w, S1);
                    if gone {
                        map(&w.k, at, 1);
                    }
                    let m = sent(S2, Plain, &data(5, 8));
                    assert_eq!(send_now(&w, S2, Plain, &m.data), (Ok(()), None), "{why}");
                    assert!(resumed(&w).is_ok(), "{why}");
                    let asid = asid_of(&w.k, SLEEPER);
                    assert_eq!(bytes_in(&w.k, asid, b.ptr, 8), m.data, "{why}");
                }
            }
        }
    });
}

/// The destination is written by a sibling, replaced or unmapped while it is prepared.
#[test]
fn another_owner_of_the_page_wins() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Act {
        Store,
        Remap,
        Unmap,
    }
    run(|| {
        let mut cases = Vec::new();
        for form in SAVED {
            for act in [Act::Store, Act::Remap, Act::Unmap] {
                for at in STEPS {
                    cases.push((form, act, at));
                }
            }
        }
        each(cases, |(form, act, at)| {
            let w = quiet_world();
            let b = buffers(Layout::OnePage, form.v2(), 20);
            park(&w, form, b);
            fork_sharing(&w, &[P]);
            let m = sent(S1, Plain, &data(17, 20));
            let error = send_with(&w, S1, Plain, &m.data, at, move |k| match act {
                Act::Store => {
                    if !page(k, RECEIVER, P).expect("mapped").flags.write {
                        private_by_other(k, P);
                    }
                    store(k, asid_of(k, RECEIVER), P + 2000, &[0x5A; 8]);
                }
                Act::Remap => {
                    unmap(k, P);
                    map(k, P, 1);
                }
                Act::Unmap => unmap(k, P),
            });
            if act == Act::Unmap {
                assert_eq!(error, Some(SyscallError::PageFault.code()));
                assert!(asleep(&w.k, SLEEPER), "the receive is as it was");
            } else {
                assert_eq!(error, None);
                let got = resumed(&w).expect("delivered");
                let mut want = image(form, b, &m, cap_reported(&w, form, b, got));
                if act == Act::Store {
                    put(&mut want, P + 2000, &[0x5A; 8]);
                }
                same_bytes(
                    &window_of(&w.k, asid_of(&w.k, SLEEPER)),
                    &want,
                    "both stores",
                );
            }
        });
    });
}

/// Another sender comes while the first prepares the output. It queues its message and leaves the
/// wake alone. Each message arrives once: with the first delivered, the second stays queued; with
/// the first not deliverable, the receiver finds both.
#[test]
fn a_second_sender_does_not_get_in_between() {
    run(|| {
        let mut cases = Vec::new();
        for form in SAVED {
            for kinds in [
                [Plain, Plain],
                [Grant, Plain],
                [Plain, Grant],
                [Call, Plain],
            ] {
                for at in STEPS {
                    for ready in [true, false] {
                        cases.push((form, kinds, at, ready));
                    }
                }
            }
        }
        each(cases, |(form, kinds, at, ready)| {
            let w = quiet_world();
            let b = buffers(Layout::TwoPages, form.v2(), 24);
            park(&w, form, b);
            fork_sharing(&w, &ALL);
            let first = sent(S1, kinds[0], &data(1, 24));
            let second = sent(S2, kinds[1], &data(2, 24));
            // A part of the world the hook can own.
            let other = Rc::new(Cell::new(None));
            let (seen, k2) = (other.clone(), kinds[1]);
            let (send, grant) = (w.send[1].0 as usize, w.grant[1].0 as usize);
            let bytes = second.data.clone();
            let error = send_with(&w, S1, kinds[0], &first.data, at, move |k| {
                let mut raw = Vec::new();
                if k2 != Plain {
                    raw.extend_from_slice(&OPCODE.to_le_bytes());
                }
                raw.extend_from_slice(&bytes);
                store(k, asid_of(k, S2), SEND_BUF, &raw);
                let last = if k2 == Grant { grant } else { NO_CAP as usize };
                let mut f = TrapFrame::new(
                    Syscall::IpcSend as usize,
                    [send, SEND_BUF, raw.len(), 0, 0, last],
                );
                let r = crate::kernel::syscall_split::try_split_dispatch_into_frame(
                    k,
                    cpu_of(S2),
                    &mut f,
                )
                .legacy();
                assert!(matches!(r, Some(Ok(()))), "{r:?}");
                assert!(asleep(k, SLEEPER), "the claimant's to wake");
                seen.set(Some(f.error_code()));
                k.with(|s| s.set_current_cpu(cpu_of(S1))).expect("online");
                if !ready {
                    cow_hook::answer_with(Some(Rc::new(|_, _, _| false)));
                }
            });
            every_cpu_answers();
            assert_eq!((error, other.get()), (None, Some(None)), "both accepted");
            // At `Installed` the page is there already; only a CPU's answer is missing.
            if let Ok(got) = resumed(&w) {
                got_it(&w, form, b, Ok(got), &first);
                assert_eq!(depth(&w), 1);
                let over = window_of(&w.k, asid_of(&w.k, SLEEPER));
                delivered_over(&w, SLEEPER, b, again(&w, form, b), &second, over);
            } else {
                assert!(!ready, "nothing kept the first from arriving");
                assert_eq!((resumed(&w), depth(&w)), (Err(WOULD_BLOCK), 2));
                delivered(&w, SLEEPER, b, again(&w, form, b), &second);
                let over = window_of(&w.k, asid_of(&w.k, SLEEPER));
                let next = recv_on(&w.k, CPU3, form.nr(), w.recv, b);
                delivered_over(&w, SLEEPER, b, next, &first, over);
            }
            assert_eq!(depth(&w), 0);
        });
    });
}

/// The endpoint is destroyed, and another one takes its place, while the output is prepared. The
/// receiver is woken without a message and nothing is written. The new endpoint gets nothing.
#[test]
fn a_replaced_endpoint_gets_nothing() {
    run(|| {
        for form in SAVED {
            for kind in [Plain, Grant, Call] {
                for at in [Step::Observed, Step::BeforeInstall, Step::Installed] {
                    let why = std::format!("{form:?} {kind:?} {at:?}");
                    let w = quiet_world();
                    let b = buffers(Layout::TwoPages, form.v2(), 24);
                    park(&w, form, b);
                    fork_sharing(&w, &ALL);
                    let ep = w.ep;
                    let error = send_with(&w, S1, kind, &data(8, 24), at, move |k| {
                        k.with(|s| {
                            s.destroy_endpoint(ep).expect("destroy");
                            assert_eq!(s.create_endpoint(4).expect("endpoint").0, ep);
                        });
                    });
                    assert!(error.is_some(), "{why}: the sender is told");
                    untouched_sleeper(&w, &why);
                    assert_eq!(depth(&w), 0, "{why}: the new endpoint");
                    assert!(!asleep(&w.k, SLEEPER), "{why}: nobody else would wake it");
                    no_envelope_of(&w, S1);
                }
            }
        }
    });
}

/// The receiver ends while the output is prepared, or once it is written.
#[test]
fn a_receiver_that_ends_is_not_woken() {
    run(|| {
        for form in SAVED {
            for kind in [Plain, Grant, Call] {
                // The direct call has a site of its own.
                let stored = match kind {
                    Call if form.v2() => "waiter_claimed",
                    _ => "parked_stored",
                };
                for at in ["receive_claimed", stored] {
                    let why = std::format!("{form:?} {kind:?} {at}");
                    let w = quiet_world();
                    let b = buffers(Layout::TwoPages, form.v2(), 24);
                    park(&w, form, b);
                    fork_sharing(&w, &ALL);
                    let k = w.k.clone();
                    race_hook::arm(at, move || {
                        k.with(|s| s.exit_task(SLEEPER, 0)).expect("exit");
                    });
                    let (trapped, _) = send_now(&w, S1, kind, &data(8, 24));
                    assert_eq!(trapped, Ok(()), "{why}");
                    assert!(
                        !matches!(status(&w.k, SLEEPER), Some(TaskStatus::Runnable)),
                        "{why}"
                    );
                    assert!(
                        !w.k.receiver_has_scheduler_membership_split_read(SLEEPER),
                        "{why}: it is not queued"
                    );
                    if at == "receive_claimed" {
                        untouched_sleeper(&w, &why);
                    }
                }
            }
        }
    });
}

/// The receiver's home CPU has no place left in its queue. The sender is told to try again and
/// nothing else has changed; with a place, the same send arrives.
#[test]
fn no_place_to_run_is_the_senders_to_retry() {
    run(|| {
        for form in SAVED {
            for kind in [Plain, Grant] {
                let w = quiet_world();
                let b = buffers(Layout::TwoPages, form.v2(), 24);
                park(&w, form, b);
                let mut promised = Vec::new();
                while let Some(p) = w.k.reserve_ipc_wake_split(SLEEPER, CPU1) {
                    promised.push(p);
                    assert!(promised.len() < 1000);
                }
                let m = sent(S1, kind, &data(6, 24));
                assert_eq!(
                    send_now(&w, S1, kind, &m.data),
                    (Ok(()), Some(WOULD_BLOCK)),
                    "{form:?} {kind:?}"
                );
                assert!(asleep(&w.k, SLEEPER));
                assert_eq!(depth(&w), 0);
                no_envelope_of(&w, S1);
                for p in promised {
                    w.k.release_ipc_wake_split(p);
                }
                assert_eq!(send_now(&w, S1, kind, &m.data), (Ok(()), None));
                got_it(&w, form, b, resumed(&w), &m);
            }
        }
    });
}

/// The deadline of the call passes while its answer is delivered: in the claim, and once the
/// answer is written. One of them ends the wait, and the answer arrives.
#[test]
fn a_reply_with_a_grant_and_its_deadline() {
    run(|| {
        for at in ["receive_claimed", "parked_stored"] {
            let c = called();
            let b = buffers(Layout::TwoPages, true, 24);
            park_on(&c.w, Form::Timed, c.reply_recv, b);
            fork_sharing(&c.w, &ALL);
            let k = c.w.k.clone();
            race_hook::arm(at, move || expire(&k));
            let bytes = data(9, 24);
            assert_eq!(reply_and_drain(&c, &bytes, true), (Ok(()), None), "{at}");
            answered(&c, Form::Timed, b, &bytes, true, None, at);
            let armed = c.w.k.with_task_tcbs_split_mut(|tcbs| {
                let t = tcbs.iter().flatten().find(|t| t.tid.0 == SLEEPER);
                t.expect("there").ipc_timeout_deadline
            });
            assert_eq!(armed, None, "{at}: the deadline ended with the receive");
            expire(&c.w.k);
            answered(&c, Form::Timed, b, &bytes, true, None, "and later");
        }
    });
}

/// A given-back receive still has its deadline.
#[test]
fn a_given_back_receive_still_expires() {
    run(|| {
        for form in [Form::Timed, Form::TimedPlain] {
            let w = quiet_world();
            let b = buffers(Layout::TwoPages, form.v2(), 8);
            park(&w, form, b);
            let k = w.k.clone();
            race_hook::arm("receive_claimed", move || expire(&k));
            // Too long for the buffer.
            let (_, error) = send_now(&w, S1, Plain, &data(4, 24));
            assert_eq!(error, Some(SyscallError::InvalidArgs.code()));
            assert!(asleep(&w.k, SLEEPER));
            expire(&w.k);
            assert_eq!(resumed(&w), Err(SyscallError::TimedOut.code()));
        }
    });
}

/// A message is queued while a delivery holds the receive, and then that delivery is refused. Its
/// sender left the wake to the claimant, who has to do it.
#[test]
fn a_message_queued_during_a_refused_delivery_wakes_the_receiver() {
    run(|| {
        for form in SAVED {
            let w = quiet_world();
            let b = buffers(Layout::TwoPages, form.v2(), 8);
            park(&w, form, b);
            let (k, to) = (w.k.clone(), w.send[1].0 as usize);
            let accepted = std::sync::Arc::new(std::sync::Mutex::new(None));
            let told = accepted.clone();
            race_hook::arm("receive_claimed", move || {
                store(&k, asid_of(&k, S2), SEND_BUF, &data(9, 8));
                let mut f = TrapFrame::new(
                    Syscall::IpcSend as usize,
                    [to, SEND_BUF, 8, 0, 0, NO_CAP as usize],
                );
                let r = crate::kernel::syscall_split::try_split_dispatch_into_frame(
                    &k,
                    cpu_of(S2),
                    &mut f,
                )
                .legacy();
                *told.lock().expect("one thread") = Some((r, f.error_code()));
                k.with(|s| s.set_current_cpu(cpu_of(S1))).expect("online");
            });
            // Too long for the buffer.
            let (_, error) = send_now(&w, S1, Plain, &data(4, 24));
            assert_eq!(error, Some(SyscallError::InvalidArgs.code()));
            let second = accepted.lock().expect("one thread").take();
            assert!(
                matches!(second, Some((Some(Ok(())), None))),
                "{form:?}: the second is accepted: {second:?}"
            );
            assert_eq!(depth(&w), 1);
            assert!(
                !asleep(&w.k, SLEEPER),
                "{form:?}: nobody else would wake it"
            );
            assert_eq!(resumed(&w), Err(WOULD_BLOCK));
            let m = sent(S2, Plain, &data(9, 8));
            delivered(&w, SLEEPER, b, again(&w, form, b), &m);
        }
    });
}

/// The delivery is complete before the receiver's own CPU saves its registers. What it saves then
/// are the arguments of its call; the result stays.
#[test]
fn a_result_older_than_the_park_capture_survives_it() {
    run(|| {
        for form in [Form::Two, Form::Timed, Form::TimedPlain] {
            for kind in [Plain, Grant] {
                let w = quiet_world();
                let b = buffers(Layout::TwoPages, form.v2(), 24);
                park(&w, form, b);
                let m = sent(S1, kind, &data(6, 24));
                assert_eq!(send_now(&w, S1, kind, &m.data), (Ok(()), None));
                let mut live = frame(form.nr(), w.recv, b);
                for lane in 0..16 {
                    live.set_user_gpr(lane, 0xDEAD_0000 + lane);
                }
                assert!(w.k.capture_outgoing_recv_user_context_split(SLEEPER, &live));
                got_it(&w, form, b, resumed(&w), &m);
                let kept = w.k.with(|s| {
                    s.with_tcbs(|t| {
                        let t = t.iter().flatten().find(|t| t.tid.0 == SLEEPER);
                        t.expect("there").user_context.user_gprs[5]
                    })
                });
                assert_eq!(kept, 0xDEAD_0005, "every other register is the live one");
            }
        }
        // A receiver that saved nothing, asleep and not claimed, is captured whole.
        let w = quiet_world();
        let b = buffers(Layout::TwoPages, false, 24);
        park(&w, Form::TwoPlain, b);
        let mut live = frame(Nr::Two, w.recv, b);
        live.set_user_gpr(0, 0x1234);
        assert!(w.k.capture_outgoing_recv_user_context_split(SLEEPER, &live));
        let lane = w.k.with(|s| {
            s.with_tcbs(|t| {
                let t = t.iter().flatten().find(|t| t.tid.0 == SLEEPER);
                t.expect("there").user_context.user_gprs[0]
            })
        });
        assert_eq!(lane, 0x1234);
    });
}

/// A capability that a refused delivery made is never there for a fork to hand on: a clone that
/// lists the receiver's capabilities at any step of a delivery that fails finds no new one.
#[test]
fn a_refused_delivery_shows_no_capability() {
    run(|| {
        for form in SAVED {
            for kind in [Grant, Call] {
                let w = quiet_world();
                let b = buffers(Layout::TwoPages, form.v2(), 24);
                park(&w, form, b);
                fork_sharing(&w, &ALL);
                let cnode = w.k.task_cnode_split(SLEEPER).expect("cnode");
                let slots = move |k: &K| {
                    k.with_capability_state_split_mut(|c| {
                        let space = c.cnode_spaces.iter().flatten().find(|s| s.id == cnode);
                        let space = kernel_ref(&space.expect("space").cspace);
                        space
                            .live_cap_ids()
                            .filter(|c| {
                                !matches!(
                                    space.get(*c).expect("live").object,
                                    CapObject::MemoryObject { .. }
                                )
                            })
                            .count()
                    })
                };
                let before = slots(&w.k);
                let k = w.k.clone();
                cow_hook::arm(Box::new(move |_| assert_eq!(slots(&k), before)));
                cow_hook::answer_with(Some(Rc::new(|_, _, _| false)));
                let r = send_now(&w, S1, kind, &data(8, 24));
                cow_hook::disarm();
                every_cpu_answers();
                assert_eq!(r, (Ok(()), None));
                assert_eq!(slots(&w.k), before, "{form:?} {kind:?}");
            }
        }
    });
}

/// The kernel's own message, a fault report, goes the same way: into a supervisor that sleeps with
/// saved state and shared pages; onto the queue, once, if its output cannot be prepared now, and
/// then the supervisor is told to receive again.
#[test]
fn a_fault_report_reaches_a_sleeping_supervisor() {
    use crate::kernel::boot::{
        FaultPolicy, FaultReportOutcome, FaultReportTarget, SupervisorFaultReportWire,
        TerminalFaultPolicySnapshot,
    };
    run(|| {
        for form in SAVED {
            for short in [None, Some(Out::Frames), Some(Out::Objects)] {
                let why = std::format!("{form:?} {short:?}");
                let w = quiet_world();
                let b = buffers(Layout::BothCross, form.v2(), 80);
                park(&w, form, b);
                fork_sharing(&w, &ALL);
                let taken = short.map(|out| take(&w.k, out, 0));
                let fault = crate::kernel::trap::FaultInfo {
                    addr: VirtAddr(0x5000),
                    access: crate::kernel::trap::FaultAccess::Write,
                    origin: crate::kernel::trap::FaultOrigin::User,
                };
                let endpoint_idx =
                    match w.k.with(|s| s.resolve_capability_for_task(SLEEPER, w.recv)) {
                        Ok(cap) => match cap.object {
                            CapObject::Endpoint { index, .. } => index,
                            other => panic!("{other:?}"),
                        },
                        Err(e) => panic!("{e:?}"),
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
                let report = SupervisorFaultReportWire {
                    faulting_tid: S2,
                    fault_addr: 0x5000,
                    access: fault.access,
                }
                .encode();
                let got =
                    w.k.deliver_fault_report_split(CpuId(2), S2, fault, &snapshot);
                let m = Sent {
                    from: 0,
                    kind: Plain,
                    data: [&[0u8, 0][..], &report[..]].concat(),
                };
                if short.is_none() {
                    assert_eq!(
                        got,
                        FaultReportOutcome::DeliveredToWaiter {
                            endpoint_idx,
                            waiter_tid: SLEEPER
                        },
                        "{why}"
                    );
                    assert_eq!(depth(&w), 0, "{why}");
                    let now = window_of(&w.k, asid_of(&w.k, SLEEPER));
                    let at = b.ptr - (P - PG);
                    assert!(resumed(&w).is_ok(), "{why}");
                    let whole = now[at..at + 2 + report.len()] == m.data[..]
                        || now[at..at + report.len()] == report[..];
                    assert!(whole, "{why}: the report");
                } else {
                    assert_eq!(got, FaultReportOutcome::Buffered { endpoint_idx }, "{why}");
                    untouched_sleeper(&w, &why);
                    assert_eq!(depth(&w), 1, "{why}: once");
                    assert_eq!(resumed(&w), Err(WOULD_BLOCK), "{why}");
                    drop(taken);
                }
            }
        }
    });
}

/// A CPU that did not acknowledge the new page of a sleeping receiver owes a fence of its own: it
/// loads its root again before it runs a user thread, once. One that was asked and answered owes
/// none, nor does one that was not asked. This holds whether the request was refused before the
/// copy or after the page was there.
#[test]
fn a_cpu_that_did_not_answer_loads_its_root_again() {
    use crate::arch::hal::take_unacknowledged;
    run(|| {
        for first in 0..4usize {
            for cpu in 0..4 {
                let _ = take_unacknowledged(CpuId(cpu));
            }
            let w = quiet_world();
            let b = buffers(Layout::BothCross, true, 80);
            park(&w, Form::Two, b);
            fork_sharing(&w, &ALL);
            for cpu in 0..4 {
                let _ = take_unacknowledged(CpuId(cpu));
            }
            let asked = Rc::new(Cell::new((0usize, 0u64, 0u64)));
            let seen = asked.clone();
            cow_hook::answer_with(Some(Rc::new(move |targets, _, _| {
                let (n, all, refused) = seen.get();
                let ok = n < first;
                seen.set((n + 1, all | targets, refused | if ok { 0 } else { targets }));
                ok
            })));
            let m = sent(S1, Plain, &data(12, 80));
            assert_eq!(send_now(&w, S1, Plain, &m.data), (Ok(()), None));
            every_cpu_answers();
            let (n, all, refused) = asked.get();
            assert!(n > 0 && all != 0, "a CPU was asked: {n} {all:#x}");
            assert_eq!(
                refused != 0,
                resumed(&w) == Err(WOULD_BLOCK),
                "first={first}"
            );
            for cpu in 0..4u8 {
                let owes = refused & 1 << cpu != 0;
                assert_eq!(
                    take_unacknowledged(CpuId(cpu)),
                    owes,
                    "first={first} cpu={cpu}"
                );
                assert!(!take_unacknowledged(CpuId(cpu)), "once");
            }
        }
    });
}
