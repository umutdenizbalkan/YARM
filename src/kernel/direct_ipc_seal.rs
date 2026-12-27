// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! IPC-SEAL2 / IPC-SF06 — one observation, one grade, one printed verdict.
//!
//! The quiescent seal used to take the waiter census first, compute its verdict from one set of
//! counter reads, and print another. Its trigger does not stop the other CPUs, so the three could
//! describe three different systems. Here they are one immutable [`SealObservation`]: the grade is a
//! pure function of it and the emitter is given nothing else.
//!
//! # The consistency contract
//!
//! A sample is: read everything (pass A) — walk the waiter table (the census) — read everything again
//! (pass B). It is *stable* when A equals B. Then, at the instant between them, every value was the
//! one read (see `StoreObservation` for why that holds for the slots too), and the waiter table did
//! not change around the census: its link and unlink counts are part of both passes.
//!
//! Stability alone does not exclude a writer that is paused half way through its own updates. It is
//! excluded per kind of writer:
//!
//! * **Slot transitions** publish the slot first and count it afterwards. `unrecorded()` derives what is
//!   not counted yet from the slots; each gap has one sign, so writers cannot hide one another.
//! * **NR 6 / NR 7 attempts** are counted first and settled last, so an attempt in progress — with
//!   whatever consume, restore, rollback or refusal it is in the middle of — shows as an attempt
//!   without a terminal. An NR 6 park that its drain has not decided is one of these.
//! * **Waiter removals**, their releases and the classification counts happen inside one IPC-lock
//!   section, and the census takes that lock between the passes: a removal begun before the census
//!   has finished when the census reads its endpoint, and its counts then differ between A and B
//!   unless they were already in both.
//! * **Publishers** are between linking a waiter and committing its lease: a reservation in flight, or
//!   an eligible waiter whose slot does not name its receive yet.
//! * **Deliveries** claim a receive's blocked state, copy, and then unlink its waiter: a leased waiter
//!   that is still linked but no longer eligible.
//!
//! # What an update in flight may excuse
//!
//! The kernel does not preempt itself: one CPU is inside at most one trap, and the CPU that samples
//! is inside this one. So no more than `other_cpus` updates can be in flight, and on a uniprocessor
//! none. A gap within that bound makes the sample *unsettled* and it is taken again, a bounded number of
//! times; still unsettled, the answer is `inconclusive`, which is not a pass. A gap beyond the bound,
//! a gap with the wrong sign, a classified violation, or a waiter/lease disagreement that no update
//! in flight accounts for is a failure at once. A failure is never sampled again.
//!
//! # What it does not cover
//!
//! An event whose CPU had decided but not yet counted it at the sampled instant belongs to the time
//! after the sample. That can only be a lock-free consume, which is inside an unsettled attempt and so
//! prevents a settled sample; the bullets above are the argument, and there is no separate check.

// Driven from the freestanding split dispatcher; a hosted `lib` build compiles no route to it. The
// tests exercise every item in every build.
#![allow(dead_code)]

use crate::kernel::direct_ack_census::{LeaseBijection, WaiterFlow};
use crate::kernel::direct_ack_store::{DirectAckStore, StoreObservation};
use crate::kernel::direct_ipc_counters::{
    DirectPathCounters, DisabledSealVerdict, PathObservation, QuiescentVerdict,
    disabled_seal_verdict,
};

/// Samples taken before an unsettled or unstable observation is reported as inconclusive.
pub(crate) const MAX_SAMPLES: u32 = 10;
/// Busy-wait before sample `n + 1`: `FIRST_PAUSE << n` spin hints, about half a million in all.
const FIRST_PAUSE: u32 = 512;

/// One direction: its attempt books and its acknowledgement store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectionObservation {
    pub(crate) path: PathObservation,
    pub(crate) store: StoreObservation,
}

impl DirectionObservation {
    pub(crate) fn read(path: &DirectPathCounters, store: &DirectAckStore) -> Self {
        Self {
            path: path.observe(),
            store: store.observe(),
        }
    }

    pub(crate) fn verdict(&self) -> QuiescentVerdict {
        QuiescentVerdict::of(self)
    }
}

/// Both directions and the waiter table's traffic, from one pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pass {
    nr6: DirectionObservation,
    nr7: DirectionObservation,
    waiters: WaiterFlow,
}

/// The four live sources one pass reads.
#[derive(Clone, Copy)]
pub(crate) struct Sources<'a> {
    pub(crate) nr6: (&'a DirectPathCounters, &'a DirectAckStore),
    pub(crate) nr7: (&'a DirectPathCounters, &'a DirectAckStore),
}

impl Sources<'static> {
    pub(crate) fn live() -> Self {
        Self {
            nr6: (
                &crate::kernel::direct_ipc_counters::REQUEST,
                crate::kernel::boot::ipccall_direct_ack::store(),
            ),
            nr7: (
                &crate::kernel::direct_ipc_counters::REPLY,
                crate::kernel::boot::ipcreply_direct_ack::store(),
            ),
        }
    }
}

impl Sources<'_> {
    fn pass(&self) -> Pass {
        Pass {
            nr6: DirectionObservation::read(self.nr6.0, self.nr6.1),
            nr7: DirectionObservation::read(self.nr7.0, self.nr7.1),
            waiters: WaiterFlow::read(),
        }
    }
}

/// The independent census of both stores, (nr6, nr7).
pub(crate) type Census = (LeaseBijection, LeaseBijection);

/// Everything the seal is graded on and everything it prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SealObservation {
    pub(crate) nr6: DirectionObservation,
    pub(crate) nr7: DirectionObservation,
    pub(crate) waiters: WaiterFlow,
    /// `None`: nobody measured it. Never read as a clean census.
    pub(crate) census: Option<Census>,
    /// The two passes agreed.
    pub(crate) stable: bool,
    /// CPUs, besides the sampling one, that could be in the kernel.
    pub(crate) other_cpus: u64,
    pub(crate) production_enabled: bool,
}

/// The seal's answer. Only `Ok` is a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SealResult {
    /// One settled observation satisfied every condition.
    Ok,
    /// A violation that no update in flight explains.
    Fail,
    /// No violation, but no settled observation either.
    Inconclusive,
    /// The independent census was not measured.
    Unobserved,
    /// The production path is disabled, so there is nothing to seal.
    Skipped,
}

impl SealResult {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Fail => "fail",
            Self::Inconclusive => "inconclusive",
            Self::Unobserved => "unobserved",
            Self::Skipped => "skipped",
        }
    }
}

/// Why a seal is not `Ok`, as bits of the summary line's `why`.
pub(crate) mod why {
    /// A fail-closed fuse, or an event of a fatal class.
    pub(crate) const FATAL: u16 = 1 << 0;
    /// Confinement decline, late fallback, broad entry, crossed terminals or occupancy bound.
    pub(crate) const RULE: u16 = 1 << 1;
    /// Books that no update in flight can explain.
    pub(crate) const MISCOUNT: u16 = 1 << 2;
    /// The waiter table and the leases disagree.
    pub(crate) const CENSUS: u16 = 1 << 3;
    /// No direct completion to attest.
    pub(crate) const NO_TRAFFIC: u16 = 1 << 4;
    /// Production disabled, and an ordinary transaction completed directly all the same.
    pub(crate) const DISABLED_LEAK: u16 = 1 << 5;
    pub(crate) const FAILURES: u16 = FATAL | RULE | MISCOUNT | CENSUS | NO_TRAFFIC | DISABLED_LEAK;
    /// The two passes differed.
    pub(crate) const UNSTABLE: u16 = 1 << 6;
    /// An update was in flight.
    pub(crate) const UNSETTLED: u16 = 1 << 7;
    pub(crate) const NO_CENSUS: u16 = 1 << 8;
    pub(crate) const DISABLED: u16 = 1 << 9;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SealGrade {
    pub(crate) result: SealResult,
    pub(crate) why: u16,
}

/// Compare one gap with what the other CPUs can have in flight.
fn gap_reason(gap: i64, other_cpus: u64) -> u16 {
    match u64::try_from(gap) {
        Ok(0) => 0,
        Ok(n) if n <= other_cpus => why::UNSETTLED,
        // Negative, or more than the CPUs there are.
        _ => why::MISCOUNT,
    }
}

/// Conditions that hold on any reading: every term only grows, so instability cannot fake one.
fn sticky_reasons(v: &QuiescentVerdict) -> u16 {
    let mut out = 0;
    if !v.fuses_clear {
        out |= why::FATAL;
    }
    if !(v.no_confinement_decline
        && v.no_fallback_after_terminal
        && v.no_broad_entry
        && v.terminals_mutually_exclusive
        && v.watermark_bounded)
    {
        out |= why::RULE;
    }
    out
}

/// Conditions that mean something only for a stable reading.
fn settled_reasons(d: &DirectionObservation, census: Option<LeaseBijection>, others: u64) -> u16 {
    let mut out = 0;
    let store = &d.store;
    let in_flight_attempts = d.path.unrecorded()[1];
    for gap in d.path.unrecorded().into_iter().chain(store.unrecorded()) {
        out |= gap_reason(gap, others);
    }
    // Reservations not resolved yet, and removals' marks not matched by a resolution yet.
    out |= gap_reason(store.slots.in_flight() as i64, others);
    let marks = store.interruptions as i64
        - (store.cancels_after_removal + store.commits_after_removal + store.slots.interrupted)
            as i64;
    out |= gap_reason(marks.abs(), others);
    if let Some(c) = census {
        // An eligible waiter whose slot does not even name its receive: its publisher may simply
        // not have got there.
        out |= gap_reason(c.waiters_awaiting_publication as i64, others);
        // A delivery (NR 1's too, which opens no attempt here) between claiming the receive and
        // unlinking its waiter.
        out |= gap_reason(c.leases_under_claim as i64, others);
        // Every other disagreement needs a publisher holding the slot, or a transaction between
        // consuming the lease and settling the waiter (or between re-arming one and republishing the
        // other). Those are visible in this same reading; what exceeds them is a violation.
        let disagreements = (c.waiters_without_lease
            - c.waiters_awaiting_publication.min(c.waiters_without_lease)
            + c.leases_without_waiter
            - c.leases_under_claim.min(c.leases_without_waiter)
            + c.identity_mismatches
            + c.generation_mismatches
            + c.receive_mismatches
            + c.duplicate_endpoint_incarnations) as u64;
        let explained = store.slots.in_flight() + in_flight_attempts.max(0) as u64;
        if disagreements > explained {
            out |= why::CENSUS;
        } else if !c.ok() {
            out |= why::UNSETTLED;
        }
    }
    out
}

/// The whole decision, from the observation alone.
pub(crate) fn grade(o: &SealObservation) -> SealGrade {
    let (nr6, nr7) = (o.nr6.verdict(), o.nr7.verdict());
    if !o.production_enabled {
        // Nothing to seal; the disabled mode's own contract still applies.
        let leak = disabled_seal_verdict(false, o.nr6.path.completed, o.nr7.path.completed)
            == DisabledSealVerdict::Violated;
        return SealGrade {
            result: if leak {
                SealResult::Fail
            } else {
                SealResult::Skipped
            },
            why: why::DISABLED | if leak { why::DISABLED_LEAK } else { 0 },
        };
    }
    let mut reasons = sticky_reasons(&nr6) | sticky_reasons(&nr7);
    if o.stable {
        reasons |= settled_reasons(&o.nr6, o.census.map(|c| c.0), o.other_cpus)
            | settled_reasons(&o.nr7, o.census.map(|c| c.1), o.other_cpus);
        if reasons & why::UNSETTLED == 0 && !(nr6.completed_positive && nr7.completed_positive) {
            reasons |= why::NO_TRAFFIC;
        }
    } else {
        reasons |= why::UNSTABLE;
    }
    if o.census.is_none() {
        reasons |= why::NO_CENSUS;
    }
    // The reasons restate the verdict's conditions as evidence; they must not be weaker than it.
    if reasons == 0 && !(nr6.ok() && nr7.ok() && o.census_ok()) {
        reasons |= why::MISCOUNT;
    }
    SealGrade {
        result: if reasons & why::FAILURES != 0 {
            SealResult::Fail
        } else if reasons & why::NO_CENSUS != 0 {
            SealResult::Unobserved
        } else if reasons != 0 {
            SealResult::Inconclusive
        } else {
            SealResult::Ok
        },
        why: reasons,
    }
}

impl SealObservation {
    /// The census was measured and is exact in both directions.
    pub(crate) fn census_ok(&self) -> bool {
        self.census.is_some_and(|(a, b)| a.ok() && b.ok())
    }
}

/// What the attestation prints: the observation it graded, the grade, and how many samples it took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SealRecord {
    pub(crate) seen: SealObservation,
    pub(crate) grade: SealGrade,
    pub(crate) samples: u32,
}

/// Take one sample: pass, census, pass.
fn sample(
    sources: &Sources<'_>,
    census: &mut dyn FnMut() -> Option<Census>,
    other_cpus: u64,
    production_enabled: bool,
) -> SealObservation {
    let first = sources.pass();
    let census = census();
    let second = sources.pass();
    SealObservation {
        nr6: second.nr6,
        nr7: second.nr7,
        waiters: second.waiters,
        census,
        stable: first == second,
        other_cpus,
        production_enabled,
    }
}

/// Sample until the grade is decided, at most [`MAX_SAMPLES`] times. Only an inconclusive sample is
/// ever taken again.
pub(crate) fn attest(
    sources: &Sources<'_>,
    census: &mut dyn FnMut() -> Option<Census>,
    other_cpus: u64,
    production_enabled: bool,
) -> SealRecord {
    let mut samples = 1;
    loop {
        let seen = sample(sources, census, other_cpus, production_enabled);
        let grade = grade(&seen);
        if grade.result != SealResult::Inconclusive || samples == MAX_SAMPLES {
            return SealRecord {
                seen,
                grade,
                samples,
            };
        }
        for _ in 0..FIRST_PAUSE << samples {
            core::hint::spin_loop();
        }
        samples += 1;
    }
}

/// IPC-SF10 — the verdict in one line, printed in every console mode.
///
/// The verbose family is suppressed by `console-quiet`, which left a quiet boot with no verdict at all.
/// This line carries the same record. Each field has a bounded width, so the longest possible line fits
/// one console record; `end=1` closes it, so a clipped line cannot be read as a complete one.
pub(crate) struct SummaryLine<'a>(pub(crate) &'a SealRecord);

/// A count that never needs more than nine digits; the largest means "at least".
struct Capped(u64);

impl core::fmt::Display for Capped {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&self.0.min(999_999_999), f)
    }
}

impl core::fmt::Display for SummaryLine<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let SealRecord {
            seen: o,
            grade,
            samples,
        } = self.0;
        let census = |b: Option<LeaseBijection>| match b {
            None => '-',
            Some(b) if b.ok() => '1',
            Some(_) => '0',
        };
        write!(
            f,
            "IPC_DIRECT_SEAL_SUMMARY v=1 result={} why={:03x} prod={} cpus={} samples={} nr6={:03x} nr7={:03x} census={}{} fatal={}/{} benign={}/{} live={}/{} end=1",
            grade.result.as_str(),
            grade.why,
            u8::from(o.production_enabled),
            o.other_cpus.saturating_add(1).min(999),
            samples,
            o.nr6.verdict().mask(),
            o.nr7.verdict().mask(),
            census(o.census.map(|c| c.0)),
            census(o.census.map(|c| c.1)),
            Capped(o.nr6.store.fatal_events()),
            Capped(o.nr7.store.fatal_events()),
            Capped(o.nr6.store.benign_events()),
            Capped(o.nr7.store.benign_events()),
            Capped(o.nr6.store.live),
            Capped(o.nr7.store.live),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::direct_ack_store::{
        AckEndpoint, AckFields, AckWaiter, DIRECT_ACK_STORE_CAPACITY, race_hook,
    };
    use crate::kernel::syscall::SyscallError;
    use std::boxed::Box;
    use std::cell::Cell;
    use std::format;
    use std::rc::Rc;
    use std::string::{String, ToString};

    #[derive(Clone, Copy)]
    struct Rig {
        nr6: (&'static DirectPathCounters, &'static DirectAckStore),
        nr7: (&'static DirectPathCounters, &'static DirectAckStore),
    }

    impl Rig {
        /// Both directions have settled traffic and one parked receiver with its lease.
        fn new() -> Self {
            let side = || {
                let path: &'static DirectPathCounters =
                    Box::leak(Box::new(DirectPathCounters::new()));
                let store: &'static DirectAckStore = Box::leak(Box::new(DirectAckStore::new()));
                path.note_attempt();
                path.note_eligible();
                publish(store, 3, 1);
                assert!(store.consume(at(3), None).ok().is_some());
                let _ = store.release_receive(at(3), W, 1, None);
                path.note_completed();
                publish(store, 3, 2);
                (path, store)
            };
            Self {
                nr6: side(),
                nr7: side(),
            }
        }

        fn sources(&self) -> Sources<'static> {
            Sources {
                nr6: self.nr6,
                nr7: self.nr7,
            }
        }

        fn attest(&self, others: u64) -> SealRecord {
            attest(
                &self.sources(),
                &mut || Some((exact(), exact())),
                others,
                true,
            )
        }

        fn attest_census(&self, nr6: LeaseBijection, others: u64) -> SealRecord {
            attest(&self.sources(), &mut || Some((nr6, exact())), others, true)
        }
    }

    const W: AckWaiter = AckWaiter::new(40, 4);

    fn at(index: usize) -> AckEndpoint {
        AckEndpoint::new(index, 1)
    }

    fn fields(index: usize, receive_generation: u64) -> AckFields {
        AckFields {
            endpoint: at(index),
            waiter: W,
            payload_user_ptr: 0x1000,
            payload_user_len: 64,
            meta_user_ptr: 0x2000,
            meta_user_len: 40,
            waiter_stamp: 0,
            receive_generation,
        }
    }

    fn publish(store: &DirectAckStore, index: usize, receive: u64) -> u64 {
        let r = store.reserve_receive(at(index), W, receive).unwrap();
        store.commit(r, fields(index, receive)).unwrap()
    }

    /// One parked receiver, one lease.
    fn exact() -> LeaseBijection {
        LeaseBijection {
            eligible_waiters: 1,
            live_leases: 1,
            ..LeaseBijection::default()
        }
    }

    fn got(r: &SealRecord) -> (SealResult, u16, u32) {
        (r.grade.result, r.grade.why, r.samples)
    }

    const FAIL: SealResult = SealResult::Fail;
    const OPEN: SealResult = SealResult::Inconclusive;

    #[test]
    fn a_settled_system_seals_in_one_sample() {
        for others in [0, 1, 7] {
            let r = Rig::new().attest(others);
            assert_eq!(got(&r), (SealResult::Ok, 0, 1));
            assert!(r.seen.stable && r.seen.nr6.verdict().ok() && r.seen.nr7.verdict().ok());
            assert_eq!(
                r.seen.nr6.store.live, 1,
                "a parked receiver keeps its lease"
            );
        }
    }

    /// SF04/SF05 — the three shapes of the archived failing boots, in both directions, now seal; the
    /// raw totals the old gate refused are still there.
    #[test]
    fn the_archived_races_seal_and_stay_visible() {
        for reply in [false, true] {
            let rig = Rig::new();
            let store = if reply { rig.nr7.1 } else { rig.nr6.1 };
            // A removal during its receive's reservation.
            let r = store.reserve_receive(at(5), W, 1).unwrap();
            let _ = store.release_receive(at(5), W, 1, None);
            assert!(store.cancel(r));
            // A removal before it, over an earlier receive's ended lease.
            publish(store, 5, 2);
            let _ = store.release_receive(at(5), W, 2, None);
            let _ = store.release_receive(at(5), W, 3, None);
            // A probe of a reservation.
            let r = store.reserve_receive(at(5), W, 4).unwrap();
            let _ = store.consume(at(5), None);
            assert!(store.cancel(r));
            assert_eq!(store.not_committed_rejection_count(), 2, "the old gate");
            assert_eq!(store.duplicate_release_rejection_count(), 1, "the old gate");
            assert_eq!(got(&rig.attest(1)), (SealResult::Ok, 0, 1));
            // One true duplicate among them, and nothing else changed.
            publish(store, 5, 5);
            let _ = store.release_receive(at(5), W, 5, None);
            assert_eq!(got(&rig.attest(1)), (SealResult::Ok, 0, 1));
            let _ = store.release_receive(at(5), W, 5, None);
            assert_eq!(got(&rig.attest(1)), (FAIL, why::FATAL, 1), "reply={reply}");
        }
    }

    /// Every ownership failure still fails, at the first sample, with other CPUs around to blame.
    #[test]
    fn every_ownership_violation_fails_at_once() {
        type Break = fn(&'static DirectPathCounters, &'static DirectAckStore);
        let cases: &[(&str, u16, Break)] = &[
            ("published after its waiter left", why::FATAL, |_, s| {
                let r = s.reserve_receive(at(5), W, 1).unwrap();
                let _ = s.release_receive(at(5), W, 1, None);
                s.commit(r, fields(5, 1)).unwrap();
                let _ = s.release_receive(at(5), W, 1, None);
            }),
            ("a lease outlived its receive", why::FATAL, |_, s| {
                publish(s, 5, 1);
                let _ = s.release_receive(at(5), W, 2, None);
            }),
            ("entitled to a reservation", why::FATAL, |_, s| {
                let r = s.reserve_receive(at(5), W, 1).unwrap();
                let _ = s.consume(at(5), Some(W));
                assert!(s.cancel(r));
            }),
            ("consumed twice", why::FATAL, |_, s| {
                publish(s, 5, 1);
                let _ = s.consume(at(5), Some(W));
                let _ = s.consume(at(5), Some(W));
            }),
            ("another waiter's lease", why::FATAL, |_, s| {
                let _ = s.release_receive(at(3), AckWaiter::new(41, 4), 2, None);
            }),
            ("another endpoint incarnation", why::FATAL, |_, s| {
                let _ = s.release_receive(AckEndpoint::new(3, 2), W, 2, None);
            }),
            ("a live lease overwritten", why::FATAL, |_, s| {
                assert!(s.reserve_receive(at(3), W, 3).is_err());
            }),
            ("no slot", why::FATAL, |_, s| {
                assert!(s.reserve(at(DIRECT_ACK_STORE_CAPACITY), W).is_err());
            }),
            ("both terminal edges", why::RULE, |_, s| {
                publish(s, 5, 1);
                let _ = s.release_receive(at(5), W, 1, None);
                let _ = s.consume(at(5), Some(W));
            }),
            ("a late fallback", why::RULE, |p, _| {
                p.note_attempt();
                p.note_eligible();
                p.note_legacy_fallback_after_decline();
            }),
            ("confinement", why::RULE, |p, _| {
                p.note_attempt();
                p.note_declined_preflight(false, true);
            }),
            ("a broad entry", why::RULE, |p, _| p.note_broad_entry()),
            ("a second terminal", why::MISCOUNT, |p, _| {
                p.note_completed()
            }),
            ("more attempts than CPUs", why::MISCOUNT, |p, _| {
                for _ in 0..2 {
                    p.note_attempt();
                    p.note_eligible();
                }
            }),
            ("a restore credit too many", why::MISCOUNT, |_, s| {
                s.skew_restores_for_test(2)
            }),
            ("a restore credit too few", why::MISCOUNT, |_, s| {
                s.skew_restores_for_test(-2)
            }),
        ];
        for (what, reason, break_it) in cases {
            for reply in [false, true] {
                let rig = Rig::new();
                let (p, s) = if reply { rig.nr7 } else { rig.nr6 };
                break_it(p, s);
                let r = rig.attest(1);
                assert_eq!(
                    (r.grade.result, r.samples),
                    (FAIL, 1),
                    "{what} (reply={reply}): {:?}",
                    r.grade
                );
                assert_ne!(r.grade.why & reason, 0, "{what}: {:#x}", r.grade.why);
            }
        }
    }

    #[test]
    fn a_boot_without_direct_traffic_has_nothing_to_attest() {
        let rig = Rig::new();
        rig.nr7.0.reset();
        assert_eq!(got(&rig.attest(1)), (FAIL, why::NO_TRAFFIC, 1));
    }

    /// The case the totals cannot see: one waiter's lease is lost while another endpoint holds one
    /// nobody waits for. Every sum balances; the census does not.
    #[test]
    fn a_lost_lease_and_an_extra_one_do_not_cancel_out() {
        let rig = Rig::new();
        let census = LeaseBijection {
            waiters_without_lease: 1,
            leases_without_waiter: 1,
            ..exact()
        };
        for others in [0, 1, 3] {
            let r = rig.attest_census(census, others);
            assert!(r.seen.nr6.verdict().ok(), "the books are clean");
            assert_eq!(got(&r), (FAIL, why::CENSUS, 1), "others={others}");
        }
        // Even when the lost one looks like a publication that has not begun.
        let census = LeaseBijection {
            waiters_awaiting_publication: 1,
            ..census
        };
        assert_eq!(rig.attest_census(census, 1).grade.result, FAIL);
        for one in [
            LeaseBijection {
                identity_mismatches: 1,
                ..exact()
            },
            LeaseBijection {
                generation_mismatches: 1,
                ..exact()
            },
            LeaseBijection {
                receive_mismatches: 1,
                ..exact()
            },
            LeaseBijection {
                duplicate_endpoint_incarnations: 1,
                ..exact()
            },
            LeaseBijection {
                live_leases: 0,
                waiters_without_lease: 1,
                ..exact()
            },
        ] {
            assert_eq!(rig.attest_census(one, 1).grade.result, FAIL, "{one:?}");
        }
    }

    /// A waiter whose publisher has not reserved yet may be one CPU's work in progress. With no other
    /// CPU, or more such waiters than CPUs, it is not.
    #[test]
    fn an_unpublished_waiter_is_excused_only_by_a_cpu_that_could_be_publishing() {
        let rig = Rig::new();
        let missing = |n: usize| LeaseBijection {
            eligible_waiters: 1 + n,
            waiters_without_lease: n,
            waiters_awaiting_publication: n,
            ..exact()
        };
        assert_eq!(
            got(&rig.attest_census(missing(1), 1)),
            (OPEN, why::UNSETTLED, MAX_SAMPLES)
        );
        assert_eq!(rig.attest_census(missing(1), 0).grade.result, FAIL);
        assert_eq!(rig.attest_census(missing(2), 1).grade.result, FAIL);
        // Likewise a delivery that has claimed a receive and not unlinked it yet.
        let claimed = LeaseBijection {
            eligible_waiters: 0,
            leases_without_waiter: 1,
            leases_under_claim: 1,
            ..exact()
        };
        assert_eq!(rig.attest_census(claimed, 1).grade.result, OPEN);
        assert_eq!(rig.attest_census(claimed, 0).grade.result, FAIL);
    }

    /// Not measured is not clean — and does not hide a violation either.
    #[test]
    fn a_missing_census_is_unobserved_and_never_a_pass() {
        let rig = Rig::new();
        let r = attest(&rig.sources(), &mut || None, 1, true);
        assert_eq!(got(&r), (SealResult::Unobserved, why::NO_CENSUS, 1));
        assert!(!r.seen.census_ok());
        assert!(SummaryLine(&r).to_string().contains(" census=-- "));
        rig.nr6.0.note_broad_entry();
        assert_eq!(
            attest(&rig.sources(), &mut || None, 1, true).grade.result,
            FAIL
        );
    }

    /// Disabled production is a legitimate skip — unless an ordinary call completed directly.
    #[test]
    fn disabled_production_is_skipped_and_still_reports_a_leak() {
        let rig = Rig::new();
        let r = attest(&rig.sources(), &mut || Some((exact(), exact())), 1, false);
        assert_eq!(got(&r), (FAIL, why::DISABLED | why::DISABLED_LEAK, 1));
        rig.nr6.0.reset();
        rig.nr7.0.reset();
        let r = attest(&rig.sources(), &mut || Some((exact(), exact())), 1, false);
        assert_eq!(got(&r), (SealResult::Skipped, why::DISABLED, 1));
        assert!(
            SummaryLine(&r)
                .to_string()
                .contains("result=skipped why=200 prod=0 ")
        );
    }

    /// Stop a production helper between its exchange and its counts, and attest from there: both
    /// passes agree, and the seal must still not pass. Once the writer has moved on it does.
    #[test]
    fn a_paused_writer_is_never_sealed_over() {
        type Step = fn(&'static DirectAckStore);
        let steps: &[(&'static str, Step)] = &[
            ("reserve_transitioned", |s| {
                let r = s.reserve_receive(at(5), W, 1).unwrap();
                assert!(s.cancel(r));
            }),
            ("reserve_won", |s| {
                let r = s.reserve_receive(at(5), W, 1).unwrap();
                assert!(s.cancel(r));
            }),
            ("cancel_transitioned", |s| {
                let r = s.reserve_receive(at(5), W, 1).unwrap();
                assert!(s.cancel(r));
            }),
            ("commit_transitioned", |s| {
                publish(s, 5, 1);
                let _ = s.release_receive(at(5), W, 1, None);
            }),
            ("consume_transitioned", |s| {
                publish(s, 5, 1);
                assert!(s.consume(at(5), None).ok().is_some());
            }),
            ("restore_transitioned", |s| {
                let seq = publish(s, 5, 1);
                assert!(s.consume(at(5), None).ok().is_some());
                assert!(s.restore(seq));
                let _ = s.release_receive(at(5), W, 1, None);
            }),
            ("release_transitioned", |s| {
                publish(s, 5, 1);
                let _ = s.release_receive(at(5), W, 1, None);
            }),
        ];
        for (site, step) in steps {
            for reply in [false, true] {
                let rig = Rig::new();
                let ran = Rc::new(Cell::new(false));
                let flag = ran.clone();
                let site: &'static str = site;
                race_hook::arm(site, move || {
                    let r = rig.attest(1);
                    assert!(r.seen.stable, "{site}: both passes agree");
                    assert_eq!(
                        got(&r),
                        (OPEN, why::UNSETTLED, MAX_SAMPLES),
                        "{site} (reply={reply})"
                    );
                    // On a uniprocessor there is no CPU it could be paused on.
                    assert_eq!(rig.attest(0).grade.result, FAIL, "{site}");
                    flag.set(true);
                });
                step(if reply { rig.nr7.1 } else { rig.nr6.1 });
                assert!(ran.get(), "{site} was reached");
                assert_eq!(rig.attest(1).grade.result, SealResult::Ok, "{site}: after");
            }
        }
    }

    /// An open attempt — including an NR 6 park its drain has not decided — is not settled.
    #[test]
    fn an_attempt_without_a_terminal_is_not_settled() {
        let rig = Rig::new();
        rig.nr6.0.note_attempt();
        assert_eq!(got(&rig.attest(1)), (OPEN, why::UNSETTLED, MAX_SAMPLES));
        rig.nr6.0.note_eligible();
        assert_eq!(got(&rig.attest(1)), (OPEN, why::UNSETTLED, MAX_SAMPLES));
        rig.nr6.0.note_failed(SyscallError::WouldBlock);
        assert_eq!(rig.attest(1).grade.result, SealResult::Ok);
    }

    /// Traffic during a sample makes it unstable and it is taken again — but only until it settles,
    /// and never past a violation.
    #[test]
    fn an_unstable_sample_is_retaken_and_a_violation_ends_the_sampling() {
        // A complete, clean receive on each of the first two walks.
        let rig = Rig::new();
        let mut walks = 0;
        let r = attest(
            &rig.sources(),
            &mut || {
                walks += 1;
                if walks <= 2 {
                    publish(rig.nr6.1, 6, walks);
                    let _ = rig.nr6.1.release_receive(at(6), W, walks, None);
                }
                Some((exact(), exact()))
            },
            1,
            true,
        );
        assert_eq!(got(&r), (SealResult::Ok, 0, 3));
        // Forever busy: bounded, and not a pass.
        let mut n = 0;
        let r = attest(
            &rig.sources(),
            &mut || {
                n += 1;
                rig.nr7.0.note_attempt();
                rig.nr7.0.note_eligible();
                rig.nr7.0.note_completed();
                Some((exact(), exact()))
            },
            1,
            true,
        );
        assert_eq!(got(&r), (OPEN, why::UNSTABLE, MAX_SAMPLES));
        assert_eq!(n, u64::from(MAX_SAMPLES));
        // A violation inside an unstable sample: no later, cleaner sample is taken.
        let mut n = 0;
        let r = attest(
            &rig.sources(),
            &mut || {
                n += 1;
                publish(rig.nr6.1, 7, 1);
                let _ = rig.nr6.1.release_receive(at(7), W, 1, None);
                let _ = rig.nr6.1.release_receive(at(7), W, 1, None);
                Some((exact(), exact()))
            },
            1,
            true,
        );
        assert_eq!((r.grade.result, n), (FAIL, 1));
        assert_ne!(r.grade.why & why::FATAL, 0);
        assert!(!r.seen.stable);
        // A stable census violation is not sampled again either, even if it would then read clean.
        let rig = Rig::new();
        let mut n = 0;
        let r = attest(
            &rig.sources(),
            &mut || {
                n += 1;
                let first = LeaseBijection {
                    leases_without_waiter: 1,
                    ..exact()
                };
                Some((if n == 1 { first } else { exact() }, exact()))
            },
            1,
            true,
        );
        assert_eq!((r.grade.result, n), (FAIL, 1));
    }

    /// What is printed is what was graded: the record does not follow the live system.
    #[test]
    fn mutation_after_the_sample_does_not_reach_the_printed_verdict() {
        let rig = Rig::new();
        let r = rig.attest(1);
        let line = SummaryLine(&r).to_string();
        rig.nr6.0.note_broad_entry();
        rig.nr6.0.note_completed();
        publish(rig.nr6.1, 9, 1);
        let _ = rig.nr6.1.release_receive(at(9), W, 1, None);
        let _ = rig.nr6.1.release_receive(at(9), W, 1, None);
        assert_eq!(SummaryLine(&r).to_string(), line);
        assert!(line.contains(" result=ok "));
        assert_eq!(
            grade(&r.seen),
            r.grade,
            "and the grade follows from it alone"
        );
        assert_eq!(
            rig.attest(1).grade.result,
            FAIL,
            "the live system has moved on"
        );
        // The emitters are handed the record and name no live source.
        let src = include_str!("direct_ipc_counters.rs");
        for f in ["fn emit_seal(", "fn emit_quiescent(", "fn emit_census("] {
            let body = src.split(f).nth(1).unwrap().split("\n}\n").next().unwrap();
            for live in [
                "REQUEST",
                "REPLY",
                "::store()",
                "_count()",
                ".load(",
                "WaiterFlow::read",
            ] {
                assert!(!body.contains(live), "{f} reads {live}");
            }
        }
    }

    /// Every field at its widest, against the real console record size; the closing field survives.
    #[test]
    fn the_summary_line_fits_the_console_at_its_widest() {
        let mut widest = Rig::new().attest(1);
        let max = StoreObservation {
            live: u64::MAX,
            entitled_of_reserved: u64::MAX / 8,
            probes_of_reserved: u64::MAX / 8,
            ..widest.seen.nr6.store
        };
        widest.seen.nr6.store = max;
        widest.seen.nr7.store = max;
        widest.seen.other_cpus = u64::MAX;
        widest.samples = MAX_SAMPLES;
        widest.grade = SealGrade {
            result: SealResult::Inconclusive,
            why: 0x3ff,
        };
        let line = SummaryLine(&widest).to_string();
        std::println!("{} {line}", line.len());
        assert!(line.len() <= crate::kernel::printk::PRB_MSG_MAX, "{line}");
        assert!(line.ends_with(" end=1"));
        assert!(line.contains("live=999999999/999999999"), "capped: {line}");
        // The other path this line takes on hardware clips at the same size, silently.
        assert!(SealResult::Inconclusive.as_str().len() >= SealResult::Unobserved.as_str().len());
        let keys: std::vec::Vec<String> = line
            .split(' ')
            .skip(1)
            .map(|w| w.split('=').next().unwrap().to_string())
            .collect();
        assert_eq!(
            keys.join(","),
            "v,result,why,prod,cpus,samples,nr6,nr7,census,fatal,benign,live,end"
        );
        let clean = format!("{}", SummaryLine(&Rig::new().attest(1)));
        assert_eq!(
            clean,
            "IPC_DIRECT_SEAL_SUMMARY v=1 result=ok why=000 prod=1 cpus=2 samples=1 nr6=7ff nr7=7ff census=11 fatal=0/0 benign=0/0 live=1/1 end=1"
        );
    }

    /// Quiet or not, the verdict line is emitted once, by the attestation, and always.
    #[test]
    fn the_summary_is_emitted_once_through_the_always_visible_path() {
        let src = include_str!("direct_ipc_counters.rs");
        let body = src
            .split("pub(crate) fn maybe_emit_quiescent_attestation(")
            .nth(1)
            .unwrap()
            .split("\n}\n")
            .next()
            .unwrap();
        // Assembled here so that this test is not itself a call site to the source scans.
        let always_visible = concat!("yarm_log_", "always!(");
        assert_eq!(src.matches(always_visible).count(), 1);
        let always = body
            .find(&format!("{always_visible}\"{{}}\""))
            .expect("in the attestation");
        assert!(body.find("emit_seal(&record)").unwrap() < always, "last");
        let mut walks = 0;
        let mut census = || {
            walks += 1;
            None
        };
        let first = crate::kernel::direct_ipc_counters::maybe_emit_quiescent_attestation(
            true,
            &mut census,
            0,
        );
        let second = crate::kernel::direct_ipc_counters::maybe_emit_quiescent_attestation(
            true,
            &mut census,
            0,
        );
        assert_eq!((first, second), (true, false));
        assert!(walks <= MAX_SAMPLES);
    }
}
