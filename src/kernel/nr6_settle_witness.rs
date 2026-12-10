// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VR1-F2 (VFS-RING1 recovery) — the directed live interleaving for NR 6's queued-lane
//! settlement. Default-off: built only with `nr6-settle-witness` (and, for its pure state
//! machine, into the hosted tests). It changes no decision of the lane; it only WAITS, bounded,
//! with no lock held, so that the two states the settlement exists for are reached on purpose
//! rather than by placement luck (VFS-RING1 Z2 reached them by timing alone).
//!
//! * **Claimed receiver** — the [`Probe`], one identified operation per boot, between two callers
//!   the witness image names by ROLE, never by a boot-assigned TID ([`Roles`]). A benchmark
//!   client declares itself the `first` role (`NR6_SETTLE_ROLE role=first`, through the existing
//!   debug-log call); another declares itself the `second`'s parent, and its next NR 11 thread is
//!   the `second`, homed on CPU 1 at its first placement ([`place_thread`]; production placement
//!   is untouched, and a home is never rewritten). The second arms the probe at its own queued-
//!   lane NR 6 admission, BEFORE it reads the admission ([`before_admission`]), only when it is
//!   executing on CPU 1, and waits — bounded — for the first role's NR 6 to the same endpoint, on
//!   CPU 0, while that endpoint's receiver is blocked in its receive. The first pairs where every
//!   NR 6 enters: the direct lane, before it consumes the receiver's acknowledgement
//!   ([`before_direct_admission`]), or the queued lane's admission if it gets there first. Both
//!   callers' CPUs and the endpoint are checked before the probe holds anything. Once paired, the
//!   first proceeds alone and takes the production delivery, whichever lane production picks: it
//!   CLAIMS the blocked receive (the one token every delivery into a blocked receive takes). It
//!   holds right after that claim, before its waiter record is cleared: in the direct lane after
//!   step (4c) ([`after_direct_claim`]), in the queued lane before the completion clears
//!   the record ([`before_waiter_clear`]); the receive is genuinely claimed and the record still
//!   present, and the hold names its site. Only then is the second released into its
//!   admission; it takes the production NR 6 path, finds the receiver claimed, publishes on the
//!   queued lane and is settled by the production settlement, which determines and reports what
//!   it found (`IPCCALL_QUEUED_SPLIT_SETTLED found=receiver_not_claimable`). The hold is released
//!   when THAT caller's settlement — its endpoint, its TID — is observed ([`note_settled`]). Any
//!   other settlement observed while the hold is up is recorded (`phase=unrelated`) and leaves
//!   the hold armed: it can neither release nor fail it. A timeout of any wait, or pairing
//!   attempts exhausted, fails the probe; each unpaired attempt is logged. (The previous witness
//!   released its hold on a global count of settlements, which could not show which call
//!   released it. Its successor paired and held only in the queued lane, which a CPU-0 caller of
//!   a CPU-0 receiver almost never reaches: production serves it in the direct lane.)
//! * **Receiver blocking** (`kind=blocked`). An NR 6 caller whose admission read finds no waiter,
//!   while that endpoint's last-seen receiver ([`note_receiver`]) is current on, or queued on,
//!   another CPU — holds ([`before_publication`]) until a receiver has published itself on the
//!   endpoint, or the bound expires, so its publication finds the receiver (`WaiterAppeared`) and
//!   the settlement finds it blocked (`found=receiver_blocked`).
//! * **Directed placement.** Both states need two CPUs. The witness image rotates balanced
//!   placement strictly over the eligible CPUs, ignoring load
//!   (`SchedDomain::balanced_choice_and_note`), so participants are spread by construction; each
//!   boot's actual placement is read from its log, not assumed. The probe's two roles are placed
//!   as above, and their CPUs are checked where they call.
//!
//! Every wait is a spin on atomics with no lock held, bounded in iterations. The probe prints
//! `NR6_SETTLE_PROBE phase=…` lines (paired, held, unrelated, released, or a failure); a blocking
//! hold prints one `NR6_SETTLE_WITNESS_HOLD kind=blocked` line with its outcome.
//!
//! Negative control `nc-nr6-settle-unrelated` (never in a product build): with the hold up, the
//! hold feeds the settlement observer a settlement of another call (the first caller's identity,
//! the same endpoint, `found=receiver_not_claimable`) — exactly the event the previous witness's
//! global count accepted — and withholds the second's release. The unrelated settlement must
//! leave the hold armed, so the hold ends only at its bound (`result=timeout unrelated_seen=1`),
//! and the grader fails the boot on that signature alone.
// Hosted builds (`hosted-dev`) compile no split syscall path, so no hook is called there.
#![cfg_attr(
    any(not(feature = "nr6-settle-witness"), feature = "hosted-dev"),
    allow(dead_code)
)]

use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Blocking holds per boot.
const MAX_HOLDS: u32 = 64;
/// The bound of one blocking hold, in spin iterations.
const HOLD_SPINS: u64 = 4_000_000;
/// Endpoints tracked (by index); the witness ignores endpoints beyond.
const ENDPOINTS: usize = 128;

/// Per endpoint, the latest receiver an NR 6 admission read found there: `tid << 16 | asid`,
/// plus one (0: none seen).
static RECEIVER: [AtomicU64; ENDPOINTS] = [const { AtomicU64::new(0) }; ENDPOINTS];
static BLOCKED_HOLDS: AtomicU32 = AtomicU32::new(0);

fn take_hold(budget: &AtomicU32) -> Option<u32> {
    let n = budget.fetch_add(1, Ordering::Relaxed);
    (n < MAX_HOLDS).then_some(n)
}

/// `tid` (in `asid`) is a receiver of `endpoint_idx`: it published itself as the endpoint's
/// waiter, or an NR 6 admission read found it waiting there.
pub(crate) fn note_receiver(endpoint_idx: usize, tid: u64, asid: u16) {
    if let Some(cell) = RECEIVER.get(endpoint_idx) {
        cell.store(((tid << 16) | u64::from(asid)) + 1, Ordering::Relaxed);
    }
}

/// A caller's admission read found no waiter (and did not deliver): if the endpoint's last-seen
/// receiver is placed on another CPU (`receiver_running(tid, asid)`), hold until a receiver has
/// published itself on `endpoint_idx` (`receiver_published` reads the live admission).
pub(crate) fn before_publication(
    endpoint_idx: usize,
    receiver_running: impl Fn(u64, u16) -> bool,
    receiver_published: impl Fn() -> bool,
) {
    let seen = RECEIVER
        .get(endpoint_idx)
        .map_or(0, |cell| cell.load(Ordering::Relaxed));
    if seen == 0 || BLOCKED_HOLDS.load(Ordering::Relaxed) >= MAX_HOLDS {
        return;
    }
    let (tid, asid) = ((seen - 1) >> 16, (seen - 1) as u16);
    if !receiver_running(tid, asid) {
        return;
    }
    let Some(n) = take_hold(&BLOCKED_HOLDS) else {
        return;
    };
    // The admission read takes the IPC lock the receiver needs to publish, so it is asked only
    // every 64 spins.
    let mut spins = 0u64;
    let caught = loop {
        if spins % 64 == 0 && receiver_published() {
            break true;
        }
        if spins >= HOLD_SPINS {
            break false;
        }
        spins += 1;
        core::hint::spin_loop();
    };
    crate::yarm_log!(
        "NR6_SETTLE_WITNESS_HOLD kind=blocked n={} endpoint={} receiver={} result={}",
        n,
        endpoint_idx,
        tid,
        if caught { "caught" } else { "timeout" }
    );
}

// ── the probe's two roles ───────────────────────────────────────────────────────────────────

/// The CPU each role must be executing on when it calls.
pub(crate) const FIRST_CPU: u32 = 0;
pub(crate) const SECOND_CPU: u32 = 1;
/// The role declarations, exactly as a benchmark client logs them.
pub(crate) const DECLARE_FIRST: &str = "NR6_SETTLE_ROLE role=first";
pub(crate) const DECLARE_SECOND_PARENT: &str = "NR6_SETTLE_ROLE role=second_parent";

/// Which role a declaration bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Declared {
    First,
    SecondParent,
}

/// The probe's participants, bound at run time from what the witness image's clients declare
/// (each a TID plus one; 0: not yet bound). Each binds once.
pub(crate) struct Roles {
    first: AtomicU64,
    second_parent: AtomicU64,
    second: AtomicU64,
}

impl Roles {
    pub(crate) const fn new() -> Self {
        Self {
            first: AtomicU64::new(0),
            second_parent: AtomicU64::new(0),
            second: AtomicU64::new(0),
        }
    }

    fn bind(cell: &AtomicU64, tid: u64) -> bool {
        cell.compare_exchange(0, tid + 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn is(cell: &AtomicU64, tid: u64) -> bool {
        cell.load(Ordering::Acquire) == tid + 1
    }

    /// `tid` logged `msg`: the role it declares and whether this bound it (`false`: that role was
    /// already bound, and the declaration changes nothing). `None`: not a declaration.
    pub(crate) fn declare(&self, tid: u64, msg: &str) -> Option<(Declared, bool)> {
        match msg {
            DECLARE_FIRST => Some((Declared::First, Self::bind(&self.first, tid))),
            DECLARE_SECOND_PARENT => {
                Some((Declared::SecondParent, Self::bind(&self.second_parent, tid)))
            }
            _ => None,
        }
    }

    /// `parent` spawned the thread `child`: true when it is the declared second's parent's first
    /// thread, which this binds as the second.
    pub(crate) fn adopt_thread(&self, parent: u64, child: u64) -> bool {
        Self::is(&self.second_parent, parent) && Self::bind(&self.second, child)
    }

    pub(crate) fn is_first(&self, tid: u64) -> bool {
        Self::is(&self.first, tid)
    }

    pub(crate) fn is_second(&self, tid: u64) -> bool {
        Self::is(&self.second, tid)
    }
}

pub(crate) static ROLES: Roles = Roles::new();

// ── the claimed-receiver probe ──────────────────────────────────────────────────────────────

/// Bounds, in spin iterations: one pairing attempt (the second's wait for the first); the
/// second's wait for the held claim; the hold's wait for the second's settlement. Pairing
/// attempts per boot (the second's NR 6 calls that arm).
pub(crate) const PAIR_SPINS: u64 = 40_000_000;
pub(crate) const CLAIM_SPINS: u64 = 40_000_000;
pub(crate) const SETTLE_SPINS: u64 = 40_000_000;
pub(crate) const MAX_ATTEMPTS: u32 = 64;

/// Probe phases. `IDLE → ARMING → WAITING → PAIRING → PAIRED → HELD → SETTLING → MATCHED → DONE`,
/// or a failure (`FAILED + Failure::code`) from `PAIRED`, `HELD` or `MATCHED`; an unpaired
/// `WAITING` returns to `IDLE`. `ARMING`, `PAIRING` and `SETTLING` are exclusive: one writer
/// fills the identities, then publishes the next phase with `Release`.
const IDLE: u32 = 0;
const ARMING: u32 = 1;
const WAITING: u32 = 2;
const PAIRING: u32 = 3;
const PAIRED: u32 = 4;
const HELD: u32 = 5;
const SETTLING: u32 = 6;
const MATCHED: u32 = 7;
const DONE: u32 = 8;
const FAILED: u32 = 16;

/// What a settlement found, as the probe records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    ReceiverNotClaimable,
    ReceiverBlocked,
    WaiterGone,
    /// A settlement that reports no receiver state (parked behind senders, endpoint gone).
    Other,
}

impl Found {
    const fn code(self) -> u32 {
        match self {
            Found::ReceiverNotClaimable => 1,
            Found::ReceiverBlocked => 2,
            Found::WaiterGone => 3,
            Found::Other => 4,
        }
    }
    const fn from_code(code: u32) -> Option<Found> {
        match code {
            1 => Some(Found::ReceiverNotClaimable),
            2 => Some(Found::ReceiverBlocked),
            3 => Some(Found::WaiterGone),
            4 => Some(Found::Other),
            _ => None,
        }
    }
    pub(crate) const fn slug(found: Option<Found>) -> &'static str {
        match found {
            Some(Found::ReceiverNotClaimable) => "receiver_not_claimable",
            Some(Found::ReceiverBlocked) => "receiver_blocked",
            Some(Found::WaiterGone) => "waiter_gone",
            Some(Found::Other) => "other",
            None => "none",
        }
    }
}

/// Why a probe failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The second waited its bound and the first never held a claim.
    ClaimNotHeld,
    /// The hold waited its bound and the second's settlement never came.
    SettleTimeout,
    /// The second's settlement found something other than a claimed receiver.
    FoundMismatch,
}

impl Failure {
    const fn code(self) -> u32 {
        match self {
            Failure::ClaimNotHeld => 1,
            Failure::SettleTimeout => 2,
            Failure::FoundMismatch => 3,
        }
    }
    const fn from_code(code: u32) -> Option<Failure> {
        match code {
            1 => Some(Failure::ClaimNotHeld),
            2 => Some(Failure::SettleTimeout),
            3 => Some(Failure::FoundMismatch),
            _ => None,
        }
    }
    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Failure::ClaimNotHeld => "claim_not_held",
            Failure::SettleTimeout => "timeout",
            Failure::FoundMismatch => "found_mismatch",
        }
    }
}

/// What [`Probe::at_admission`] made of one NR 6 admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Admission {
    /// Not part of the probe.
    NotInvolved,
    /// A role caller on the wrong CPU: the probe does not arm (second) or pair (first) with it.
    WrongCpu { second: bool, cpu: u32 },
    /// The second waited for the first and none came; nothing is held and the probe is idle
    /// (`attempt` counts from 1).
    SecondUnpaired { attempt: u32 },
    /// The second, paired, released into its admission while the first holds the claim.
    SecondReleased { attempt: u32 },
    /// The second, paired, and the first never held a claim in the bound (probe failed).
    SecondTimedOut,
    /// The second, paired, and the probe ended before it was released.
    SecondAborted,
    /// The first role's caller, paired with the waiting second: it proceeds to its delivery.
    FirstPaired { attempt: u32 },
}

/// What [`Probe::settled`] made of one settlement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Settled {
    /// Not while the hold is up: not observed.
    Ignored,
    /// The paired second's settlement: it releases the hold.
    Matched,
    /// Another call's settlement while the hold is up (the `n`th): recorded; the hold stays armed.
    Unrelated { n: u32 },
}

/// The identities and the verdict of the probe's one operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Released {
    pub(crate) endpoint: usize,
    pub(crate) first: u64,
    pub(crate) second: u64,
    pub(crate) receiver: u64,
    pub(crate) found: Option<Found>,
    pub(crate) record_index: u64,
    pub(crate) record_generation: u64,
    pub(crate) spins: u64,
    /// `None`: matched (the second's settlement found a claimed receiver).
    pub(crate) failure: Option<Failure>,
    /// Unrelated settlements observed while the hold was up, and the first of them.
    pub(crate) unrelated_seen: u32,
    pub(crate) unrelated_tid: u64,
    pub(crate) unrelated_endpoint: usize,
}

/// The claimed-receiver probe: one identified operation per boot (see the module docs).
pub(crate) struct Probe {
    phase: AtomicU32,
    /// The second may enter its admission (set by the hold after it is up).
    go: AtomicU32,
    attempts: AtomicU32,
    endpoint: AtomicUsize,
    first: AtomicU64,
    first_cpu: AtomicU32,
    second: AtomicU64,
    second_cpu: AtomicU32,
    receiver: AtomicU64,
    found: AtomicU32,
    record_index: AtomicU64,
    record_generation: AtomicU64,
    unrelated_seen: AtomicU32,
    unrelated_tid: AtomicU64,
    unrelated_endpoint: AtomicUsize,
    /// A wrong-CPU refusal has been reported (bit 0: second, bit 1: first).
    refused: AtomicU32,
}

impl Probe {
    pub(crate) const fn new() -> Self {
        Self {
            phase: AtomicU32::new(IDLE),
            go: AtomicU32::new(0),
            attempts: AtomicU32::new(0),
            endpoint: AtomicUsize::new(0),
            first: AtomicU64::new(0),
            first_cpu: AtomicU32::new(0),
            second: AtomicU64::new(0),
            second_cpu: AtomicU32::new(0),
            receiver: AtomicU64::new(0),
            found: AtomicU32::new(0),
            record_index: AtomicU64::new(0),
            record_generation: AtomicU64::new(0),
            unrelated_seen: AtomicU32::new(0),
            unrelated_tid: AtomicU64::new(0),
            unrelated_endpoint: AtomicUsize::new(0),
            refused: AtomicU32::new(0),
        }
    }

    fn terminal(phase: u32) -> bool {
        phase >= DONE
    }

    fn failure_of(phase: u32) -> Option<Failure> {
        if phase > FAILED {
            Failure::from_code(phase - FAILED)
        } else {
            None
        }
    }

    fn fail(&self, from: u32, why: Failure) -> bool {
        self.phase
            .compare_exchange(
                from,
                FAILED + why.code(),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// A wrong-CPU refusal, reported once per role.
    fn wrong_cpu(&self, second: bool, cpu: u32) -> Admission {
        let bit = if second { 1 } else { 2 };
        if self.refused.fetch_or(bit, Ordering::Relaxed) & bit != 0 {
            return Admission::NotInvolved;
        }
        Admission::WrongCpu { second, cpu }
    }

    /// One NR 6 admission of `tid` on `cpu` to `endpoint`, BEFORE its admission read.
    /// `receiver_blocked` reads the live admission: the receiver's TID if it is blocked in its
    /// receive there. The spins bound the waits taken here.
    pub(crate) fn at_admission(
        &self,
        roles: &Roles,
        endpoint: usize,
        tid: u64,
        cpu: u32,
        receiver_blocked: impl Fn() -> Option<u64>,
        pair_spins: u64,
        claim_spins: u64,
    ) -> Admission {
        if roles.is_second(tid) {
            if self.phase.load(Ordering::Acquire) != IDLE {
                return Admission::NotInvolved;
            }
            if cpu != SECOND_CPU {
                return self.wrong_cpu(true, cpu);
            }
            return self.as_second(endpoint, tid, cpu, pair_spins, claim_spins);
        }
        self.at_direct_admission(roles, endpoint, tid, cpu, receiver_blocked)
    }

    /// One NR 6 of `tid` on `cpu` to `endpoint` entering the direct lane, BEFORE it consumes the
    /// receiver's acknowledgement. Only the first role pairs here; the second arms only in the
    /// queued lane ([`Self::at_admission`]), where it waits before its admission read.
    pub(crate) fn at_direct_admission(
        &self,
        roles: &Roles,
        endpoint: usize,
        tid: u64,
        cpu: u32,
        receiver_blocked: impl Fn() -> Option<u64>,
    ) -> Admission {
        if roles.is_first(tid) && self.phase.load(Ordering::Acquire) == WAITING {
            if cpu != FIRST_CPU {
                return self.wrong_cpu(false, cpu);
            }
            return self.as_first(endpoint, tid, cpu, receiver_blocked);
        }
        Admission::NotInvolved
    }

    fn as_second(
        &self,
        endpoint: usize,
        tid: u64,
        cpu: u32,
        pair_spins: u64,
        claim_spins: u64,
    ) -> Admission {
        if self.attempts.load(Ordering::Relaxed) >= MAX_ATTEMPTS
            || self
                .phase
                .compare_exchange(IDLE, ARMING, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
        {
            return Admission::NotInvolved;
        }
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed) + 1;
        self.endpoint.store(endpoint, Ordering::Relaxed);
        self.second.store(tid, Ordering::Relaxed);
        self.second_cpu.store(cpu, Ordering::Relaxed);
        self.phase.store(WAITING, Ordering::Release);
        // Wait for the first role's admission to pair.
        let mut spins = 0u64;
        loop {
            match self.phase.load(Ordering::Acquire) {
                WAITING if spins >= pair_spins => {
                    if self
                        .phase
                        .compare_exchange(WAITING, IDLE, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        return Admission::SecondUnpaired { attempt };
                    }
                }
                // The first is writing its identity: it finishes without waiting on us.
                WAITING | PAIRING => {}
                _ => break,
            }
            spins = spins.saturating_add(1);
            core::hint::spin_loop();
        }
        // Paired: wait for the hold. Bounded while the claim is not yet held; once it is, the
        // hold's own bound ends the probe.
        let mut spins = 0u64;
        loop {
            if self.go.load(Ordering::Acquire) == 1 {
                return Admission::SecondReleased { attempt };
            }
            let phase = self.phase.load(Ordering::Acquire);
            if Self::terminal(phase) {
                return Admission::SecondAborted;
            }
            if phase == PAIRED && spins >= claim_spins && self.fail(PAIRED, Failure::ClaimNotHeld) {
                return Admission::SecondTimedOut;
            }
            spins = spins.saturating_add(1);
            core::hint::spin_loop();
        }
    }

    fn as_first(
        &self,
        endpoint: usize,
        tid: u64,
        cpu: u32,
        receiver_blocked: impl Fn() -> Option<u64>,
    ) -> Admission {
        if self.endpoint.load(Ordering::Relaxed) != endpoint {
            return Admission::NotInvolved;
        }
        let Some(receiver) = receiver_blocked() else {
            return Admission::NotInvolved;
        };
        if self
            .phase
            .compare_exchange(WAITING, PAIRING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Admission::NotInvolved;
        }
        // Exclusive now: the endpoint the second armed with is the one this caller is calling.
        if self.endpoint.load(Ordering::Relaxed) != endpoint {
            self.phase.store(WAITING, Ordering::Release);
            return Admission::NotInvolved;
        }
        self.first.store(tid, Ordering::Relaxed);
        self.first_cpu.store(cpu, Ordering::Relaxed);
        self.receiver.store(receiver, Ordering::Relaxed);
        self.phase.store(PAIRED, Ordering::Release);
        Admission::FirstPaired {
            attempt: self.attempts.load(Ordering::Relaxed),
        }
    }

    /// A delivery on `cpu` that has claimed `waiter_tid`'s blocked receive on `endpoint`, its
    /// waiter record not yet cleared: if this is the paired first's delivery, hold until the
    /// second's settlement is observed, or the bound. `caller`: the delivering caller where the
    /// site knows it (it must then be the first). `on_held` runs once the hold is up and answers
    /// whether to release the second (the negative control withholds it). `None`: not the
    /// probe's delivery.
    pub(crate) fn before_clear(
        &self,
        endpoint: usize,
        cpu: u32,
        caller: Option<u64>,
        waiter_tid: u64,
        settle_spins: u64,
        on_held: impl FnOnce(&Self) -> bool,
    ) -> Option<Released> {
        if self.phase.load(Ordering::Acquire) != PAIRED
            || self.endpoint.load(Ordering::Relaxed) != endpoint
            || self.first_cpu.load(Ordering::Relaxed) != cpu
            || self.receiver.load(Ordering::Relaxed) != waiter_tid
            || caller.is_some_and(|c| self.first.load(Ordering::Relaxed) != c)
        {
            return None;
        }
        self.phase
            .compare_exchange(PAIRED, HELD, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        if on_held(self) {
            self.go.store(1, Ordering::Release);
        }
        let mut spins = 0u64;
        loop {
            let phase = self.phase.load(Ordering::Acquire);
            match phase {
                MATCHED => {
                    let ok = Found::from_code(self.found.load(Ordering::Relaxed))
                        == Some(Found::ReceiverNotClaimable);
                    if ok {
                        self.phase.store(DONE, Ordering::Release);
                    } else {
                        self.fail(MATCHED, Failure::FoundMismatch);
                    }
                    break;
                }
                _ if phase > FAILED => break,
                // The second's settlement is being recorded: its verdict follows.
                SETTLING => {}
                _ if spins >= settle_spins => {
                    if self.fail(HELD, Failure::SettleTimeout) {
                        break;
                    }
                }
                _ => {}
            }
            spins += 1;
            core::hint::spin_loop();
        }
        Some(self.released(spins))
    }

    /// A `WaiterAppeared` settlement of `tid`'s call on `endpoint` completed, finding `found`;
    /// `record` is that call's reply record. While the hold is up, only the paired second's
    /// settlement releases it; any other is recorded and leaves it armed.
    pub(crate) fn settled(
        &self,
        endpoint: usize,
        tid: u64,
        found: Found,
        record_index: u64,
        record_generation: u64,
    ) -> Settled {
        if self.phase.load(Ordering::Acquire) != HELD {
            return Settled::Ignored;
        }
        if self.endpoint.load(Ordering::Relaxed) != endpoint
            || self.second.load(Ordering::Relaxed) != tid
        {
            let n = self.unrelated_seen.fetch_add(1, Ordering::AcqRel) + 1;
            if n == 1 {
                self.unrelated_tid.store(tid, Ordering::Relaxed);
                self.unrelated_endpoint.store(endpoint, Ordering::Relaxed);
            }
            return Settled::Unrelated { n };
        }
        if self
            .phase
            .compare_exchange(HELD, SETTLING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Settled::Ignored;
        }
        self.found.store(found.code(), Ordering::Relaxed);
        self.record_index.store(record_index, Ordering::Relaxed);
        self.record_generation
            .store(record_generation, Ordering::Relaxed);
        self.phase.store(MATCHED, Ordering::Release);
        Settled::Matched
    }

    fn released(&self, spins: u64) -> Released {
        let failure = Self::failure_of(self.phase.load(Ordering::Acquire));
        Released {
            endpoint: self.endpoint.load(Ordering::Relaxed),
            first: self.first.load(Ordering::Relaxed),
            second: self.second.load(Ordering::Relaxed),
            receiver: self.receiver.load(Ordering::Relaxed),
            found: Found::from_code(self.found.load(Ordering::Relaxed)),
            record_index: self.record_index.load(Ordering::Relaxed),
            record_generation: self.record_generation.load(Ordering::Relaxed),
            spins,
            failure,
            unrelated_seen: self.unrelated_seen.load(Ordering::Acquire),
            unrelated_tid: self.unrelated_tid.load(Ordering::Relaxed),
            unrelated_endpoint: self.unrelated_endpoint.load(Ordering::Relaxed),
        }
    }
}

pub(crate) static PROBE: Probe = Probe::new();

/// Hook: `tid` logged `msg` (the debug-log call). A role declaration binds that role.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn observe_user_marker(tid: u64, msg: &str) {
    if let Some((role, bound)) = ROLES.declare(tid, msg) {
        crate::yarm_log!(
            "NR6_SETTLE_ROLE_BOUND role={} tid={} result={}",
            match role {
                Declared::First => "first",
                Declared::SecondParent => "second_parent",
            },
            tid,
            if bound { "ok" } else { "already_bound" }
        );
    }
}

/// Hook: `parent_tid` spawned the thread `tid` (NR 11), before its first enqueue. The declared
/// second's parent's first thread is the second, homed on [`SECOND_CPU`]: its first placement
/// then commits there (a home is fixed once and never rewritten).
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn place_thread(shared: &crate::runtime::SharedKernel, parent_tid: u64, tid: u64) {
    use crate::kernel::scheduler::CpuId;
    if !ROLES.adopt_thread(parent_tid, tid) {
        return;
    }
    let home = shared.fix_home_cpu_split(tid, CpuId(SECOND_CPU as u8));
    crate::yarm_log!(
        "NR6_SETTLE_PLACE role=second parent={} tid={} home={} result={}",
        parent_tid,
        tid,
        home.0,
        if u32::from(home.0) == SECOND_CPU {
            "ok"
        } else {
            "off_target"
        }
    );
}

/// The live admission of `endpoint_idx`, through the same lock-free split read the queued lane
/// uses next: the receiver's TID if it is blocked in its recv-v2 receive there.
#[cfg(feature = "nr6-settle-witness")]
fn receiver_blocked(shared: &crate::runtime::SharedKernel, endpoint_idx: usize) -> Option<u64> {
    use crate::kernel::boot::EndpointSendAdmission;
    match shared.endpoint_send_admission_split_read(endpoint_idx) {
        EndpointSendAdmission::ReceiverWaiter(w) => shared
            .is_task_recv_v2_blocked_split_read(w.tid.0)
            .then_some(w.tid.0),
        _ => None,
    }
}

/// Hook: a queued-lane NR 6 admission of `tid` on `cpu` to `endpoint_idx`, before its admission
/// read. The second arms here; a first that reaches the queued lane while the second waits
/// pairs here.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn before_admission(
    shared: &crate::runtime::SharedKernel,
    endpoint_idx: usize,
    tid: u64,
    cpu: crate::kernel::scheduler::CpuId,
) {
    let cpu = u32::from(cpu.0);
    let adm = PROBE.at_admission(
        &ROLES,
        endpoint_idx,
        tid,
        cpu,
        || receiver_blocked(shared, endpoint_idx),
        PAIR_SPINS,
        CLAIM_SPINS,
    );
    log_admission(endpoint_idx, tid, cpu, adm, "queued");
}

/// Hook: an NR 6 of `tid` on `cpu` to `endpoint_idx` in the direct lane, every check passed,
/// before it consumes the receiver's acknowledgement. Only the first role pairs here.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn before_direct_admission(
    shared: &crate::runtime::SharedKernel,
    endpoint_idx: usize,
    tid: u64,
    cpu: crate::kernel::scheduler::CpuId,
) {
    let cpu = u32::from(cpu.0);
    let adm = PROBE.at_direct_admission(&ROLES, endpoint_idx, tid, cpu, || {
        receiver_blocked(shared, endpoint_idx)
    });
    log_admission(endpoint_idx, tid, cpu, adm, "direct");
}

#[cfg(feature = "nr6-settle-witness")]
fn log_admission(endpoint_idx: usize, tid: u64, cpu: u32, adm: Admission, lane: &str) {
    let p = &PROBE;
    match adm {
        Admission::FirstPaired { attempt } => crate::yarm_log!(
            "NR6_SETTLE_PROBE phase=paired lane={} endpoint={} first={} first_cpu={} second={} second_cpu={} receiver={} attempt={}",
            lane,
            endpoint_idx,
            tid,
            cpu,
            p.second.load(Ordering::Relaxed),
            p.second_cpu.load(Ordering::Relaxed),
            p.receiver.load(Ordering::Relaxed),
            attempt
        ),
        Admission::SecondUnpaired { attempt } => crate::yarm_log!(
            "NR6_SETTLE_PROBE phase=unpaired second={} attempt={} max={} result={}",
            tid,
            attempt,
            MAX_ATTEMPTS,
            if attempt >= MAX_ATTEMPTS {
                "exhausted"
            } else {
                "retry"
            }
        ),
        Admission::WrongCpu { second, cpu } => crate::yarm_log!(
            "NR6_SETTLE_PROBE phase=refused role={} tid={} cpu={} want_cpu={} lane={} result=wrong_cpu",
            if second { "second" } else { "first" },
            tid,
            cpu,
            if second { SECOND_CPU } else { FIRST_CPU },
            lane
        ),
        Admission::SecondTimedOut => crate::yarm_log!(
            "NR6_SETTLE_PROBE phase=second endpoint={} first={} second={} result={}",
            endpoint_idx,
            p.first.load(Ordering::Relaxed),
            tid,
            Failure::ClaimNotHeld.slug()
        ),
        _ => {}
    }
}

fn log_unrelated(endpoint_idx: usize, tid: u64, found: Found, n: u32) {
    crate::yarm_log!(
        "NR6_SETTLE_PROBE phase=unrelated endpoint={} tid={} found={} n={} hold=armed",
        endpoint_idx,
        tid,
        Found::slug(Some(found)),
        n
    );
}

/// Hook: a queued-lane blocked-waiter delivery's completion on `cpu` is about to clear
/// `waiter_tid`'s waiter record on `endpoint_idx` (no lock held). Its claim on the receive was
/// taken by the delivery; the caller is not known here.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn before_waiter_clear(
    endpoint_idx: usize,
    cpu: crate::kernel::scheduler::CpuId,
    waiter_tid: u64,
) {
    hold(endpoint_idx, u32::from(cpu.0), None, waiter_tid, "queued");
}

/// Hook: the direct lane's NR 6 of `caller`, executing here, has just claimed the blocked receive
/// `ack` names (step 4c): before its first mutation and before it claims the receiver's waiter
/// record (no lock held).
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn after_direct_claim(
    shared: &crate::runtime::SharedKernel,
    ack: &crate::kernel::ipccall_direct::BlockedServerAck,
    caller: u64,
) {
    let cpu = u32::from(shared.executing_cpu_split().0);
    hold(
        ack.endpoint_index,
        cpu,
        Some(caller),
        ack.server.tid.0,
        "direct",
    );
}

/// The hold, at either claim site: while `waiter_tid`'s receive is claimed and its record is
/// still published.
#[cfg(feature = "nr6-settle-witness")]
fn hold(endpoint_idx: usize, cpu: u32, caller: Option<u64>, waiter_tid: u64, site: &str) {
    let held = |p: &Probe| {
        crate::yarm_log!(
            "NR6_SETTLE_PROBE phase=held site={} endpoint={} first={} second={} receiver={}",
            site,
            endpoint_idx,
            p.first.load(Ordering::Relaxed),
            p.second.load(Ordering::Relaxed),
            waiter_tid
        );
        if cfg!(feature = "nc-nr6-settle-unrelated") {
            // The control: another call's settlement (the first's identity, this endpoint, the
            // state the second would report), and the second is never released.
            let first = p.first.load(Ordering::Relaxed);
            let f = Found::ReceiverNotClaimable;
            if let Settled::Unrelated { n } = p.settled(endpoint_idx, first, f, 0, 0) {
                log_unrelated(endpoint_idx, first, f, n);
            }
            return false;
        }
        true
    };
    let Some(r) = PROBE.before_clear(endpoint_idx, cpu, caller, waiter_tid, SETTLE_SPINS, held)
    else {
        return;
    };
    crate::yarm_log!(
        "NR6_SETTLE_PROBE phase=released site={} endpoint={} first={} second={} receiver={} found={} record_index={} record_generation={} spins={} unrelated_seen={} unrelated_tid={} unrelated_endpoint={} result={}",
        site,
        r.endpoint,
        r.first,
        r.second,
        r.receiver,
        Found::slug(r.found),
        r.record_index,
        r.record_generation,
        r.spins,
        r.unrelated_seen,
        r.unrelated_tid,
        r.unrelated_endpoint,
        r.failure.map_or("matched", Failure::slug)
    );
}

/// Hook: a `WaiterAppeared` settlement of `tid`'s call on `endpoint_idx` completed.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn note_settled(
    endpoint_idx: usize,
    tid: u64,
    settled: &crate::kernel::boot::WaiterAppearedSettlement,
    record_index: usize,
    record_generation: u64,
) {
    use crate::kernel::boot::{WaiterAppearedSettlement as S, WaiterAppearedState as F};
    let state = match settled {
        S::Enqueued { found, .. } | S::QueueFull { found } => Some(*found),
        #[cfg(feature = "nc-nr6-waiter-refuse")]
        S::OriginalRefuse(found) => Some(*found),
        _ => None,
    };
    let found = match state {
        Some(F::ReceiverNotClaimable) => Found::ReceiverNotClaimable,
        Some(F::ReceiverBlocked) => Found::ReceiverBlocked,
        Some(F::WaiterGone) => Found::WaiterGone,
        None => Found::Other,
    };
    let r = PROBE.settled(
        endpoint_idx,
        tid,
        found,
        record_index as u64,
        record_generation,
    );
    if let Settled::Unrelated { n } = r {
        log_unrelated(endpoint_idx, tid, found, n);
    }
}

#[cfg(test)]
mod tests {
    //! The probe's state machine, driven by two real threads standing for the two CPUs (and, for
    //! the failure paths, step by step). The kernel hooks are thin: they pass the live admission,
    //! the CPU and the settlement through to exactly these transitions.
    use super::*;
    extern crate std;
    use std::sync::atomic::AtomicBool;
    use std::thread;

    const EP: usize = 10;
    const FIRST: u64 = 10012;
    const PARENT: u64 = 10013;
    const SECOND: u64 = 30001;
    const OTHER: u64 = 10014;
    const RECEIVER_TID: u64 = 10002;

    /// Roles as the witness image binds them: client 0 the first, client 1's thread the second.
    fn roles() -> Roles {
        let r = Roles::new();
        assert_eq!(
            r.declare(FIRST, DECLARE_FIRST),
            Some((Declared::First, true))
        );
        assert_eq!(
            r.declare(PARENT, DECLARE_SECOND_PARENT),
            Some((Declared::SecondParent, true))
        );
        assert!(r.adopt_thread(PARENT, SECOND));
        r
    }

    #[test]
    fn roles_bind_once_from_their_declarations_and_only_the_parents_first_thread_is_second() {
        let r = Roles::new();
        assert_eq!(r.declare(FIRST, "NR6_SETTLE_ROLE role=first "), None);
        assert_eq!(r.declare(FIRST, "VP1_CLIENT_READY idx=0"), None);
        assert!(!r.adopt_thread(PARENT, SECOND), "no parent declared yet");
        assert_eq!(
            r.declare(FIRST, DECLARE_FIRST),
            Some((Declared::First, true))
        );
        assert_eq!(
            r.declare(OTHER, DECLARE_FIRST),
            Some((Declared::First, false))
        );
        assert!(r.is_first(FIRST) && !r.is_first(OTHER));
        assert_eq!(
            r.declare(PARENT, DECLARE_SECOND_PARENT),
            Some((Declared::SecondParent, true))
        );
        assert!(!r.adopt_thread(OTHER, SECOND), "another task's thread");
        assert!(r.adopt_thread(PARENT, SECOND));
        assert!(!r.adopt_thread(PARENT, SECOND + 1), "only the first thread");
        assert!(r.is_second(SECOND) && !r.is_second(SECOND + 1) && !r.is_second(PARENT));
    }

    /// The whole operation on two threads: the second arms on CPU 1, the first pairs on CPU 0,
    /// the claim is held, the second is released into its admission and settled — the hold
    /// releases on THAT settlement and on nothing earlier.
    #[test]
    fn the_paired_seconds_settlement_and_only_it_releases_the_held_claim() {
        let p = Probe::new();
        let r = roles();
        let claimed = AtomicBool::new(false);
        let released = thread::scope(|s| {
            let second = s.spawn(|| {
                let a = p.at_admission(&r, EP, SECOND, 1, || None, u64::MAX, u64::MAX);
                assert_eq!(a, Admission::SecondReleased { attempt: 1 });
                // Released only once the claim is held.
                assert!(claimed.load(Ordering::Acquire));
                assert_eq!(p.phase.load(Ordering::Acquire), HELD);
                assert_eq!(
                    p.settled(EP, SECOND, Found::ReceiverNotClaimable, 4, 7),
                    Settled::Matched
                );
            });
            let first = s.spawn(|| {
                while p.phase.load(Ordering::Acquire) != WAITING {
                    core::hint::spin_loop();
                }
                let a = p.at_admission(&r, EP, FIRST, 0, || Some(RECEIVER_TID), 0, 0);
                assert_eq!(a, Admission::FirstPaired { attempt: 1 });
                // The production delivery claims the receive, then its completion holds.
                claimed.store(true, Ordering::Release);
                p.before_clear(EP, 0, None, RECEIVER_TID, u64::MAX, |_| true)
            });
            second.join().unwrap();
            first.join().unwrap()
        })
        .expect("the paired first's delivery holds");
        assert_eq!(released.failure, None);
        assert_eq!(
            (released.first, released.second, released.receiver),
            (FIRST, SECOND, RECEIVER_TID)
        );
        assert_eq!(released.found, Some(Found::ReceiverNotClaimable));
        assert_eq!((released.record_index, released.record_generation), (4, 7));
        assert_eq!(released.unrelated_seen, 0);
        assert_eq!(p.phase.load(Ordering::Acquire), DONE);
        // One operation per boot: nothing arms again.
        assert_eq!(
            p.at_admission(&r, EP, SECOND, 1, || None, 0, 0),
            Admission::NotInvolved
        );
    }

    /// The same operation when production serves the first in the direct lane: it pairs where
    /// every NR 6 enters, and holds right after its direct claim on the receive, as itself.
    #[test]
    fn the_first_pairs_in_the_direct_lane_and_holds_its_own_direct_claim() {
        let p = Probe::new();
        let r = roles();
        let released = thread::scope(|s| {
            let second = s.spawn(|| {
                let a = p.at_admission(&r, EP, SECOND, 1, || None, u64::MAX, u64::MAX);
                assert_eq!(a, Admission::SecondReleased { attempt: 1 });
                assert_eq!(
                    p.settled(EP, SECOND, Found::ReceiverNotClaimable, 5, 9),
                    Settled::Matched
                );
            });
            let first = s.spawn(|| {
                while p.phase.load(Ordering::Acquire) != WAITING {
                    core::hint::spin_loop();
                }
                let a = p.at_direct_admission(&r, EP, FIRST, 0, || Some(RECEIVER_TID));
                assert_eq!(a, Admission::FirstPaired { attempt: 1 });
                // Another caller's claim of the same receive on the same CPU is not the probe's.
                let other = p.before_clear(EP, 0, Some(OTHER), RECEIVER_TID, 0, |_| true);
                assert!(other.is_none());
                assert_eq!(p.phase.load(Ordering::Acquire), PAIRED);
                p.before_clear(EP, 0, Some(FIRST), RECEIVER_TID, u64::MAX, |_| true)
            });
            second.join().unwrap();
            first.join().unwrap()
        })
        .expect("the paired first's direct claim holds");
        assert_eq!(released.failure, None);
        assert_eq!(released.found, Some(Found::ReceiverNotClaimable));
        assert_eq!((released.record_index, released.record_generation), (5, 9));
        assert_eq!(p.phase.load(Ordering::Acquire), DONE);
    }

    /// The direct lane never arms the second, and pairs the first only on CPU 0 while the
    /// second waits, on the second's endpoint, with the receiver blocked.
    #[test]
    fn the_direct_lane_pairs_only_the_waiting_first() {
        let p = Probe::new();
        let r = roles();
        let blocked = || Some(RECEIVER_TID);
        assert_eq!(
            p.at_direct_admission(&r, EP, SECOND, 1, blocked),
            Admission::NotInvolved
        );
        assert_eq!(
            p.phase.load(Ordering::Acquire),
            IDLE,
            "the second arms only queued"
        );
        assert_eq!(
            p.at_direct_admission(&r, EP, FIRST, 0, blocked),
            Admission::NotInvolved,
            "nothing is waiting"
        );
        p.endpoint.store(EP, Ordering::Relaxed);
        p.second.store(SECOND, Ordering::Relaxed);
        p.phase.store(WAITING, Ordering::Release);
        assert_eq!(
            p.at_direct_admission(&r, EP, OTHER, 0, blocked),
            Admission::NotInvolved
        );
        assert_eq!(
            p.at_direct_admission(&r, EP + 1, FIRST, 0, blocked),
            Admission::NotInvolved
        );
        assert_eq!(
            p.at_direct_admission(&r, EP, FIRST, 0, || None),
            Admission::NotInvolved
        );
        assert_eq!(
            p.at_direct_admission(&r, EP, FIRST, 1, blocked),
            Admission::WrongCpu {
                second: false,
                cpu: 1
            }
        );
        assert_eq!(p.phase.load(Ordering::Acquire), WAITING);
        assert_eq!(
            p.at_direct_admission(&r, EP, FIRST, 0, blocked),
            Admission::FirstPaired { attempt: 0 }
        );
        assert_eq!(p.phase.load(Ordering::Acquire), PAIRED);
    }

    /// Step-by-step setup to a paired operation (first on CPU 0, second on CPU 1).
    fn paired(p: &Probe) {
        p.attempts.store(1, Ordering::Relaxed);
        p.endpoint.store(EP, Ordering::Relaxed);
        p.second.store(SECOND, Ordering::Relaxed);
        p.second_cpu.store(1, Ordering::Relaxed);
        p.first.store(FIRST, Ordering::Relaxed);
        p.first_cpu.store(0, Ordering::Relaxed);
        p.receiver.store(RECEIVER_TID, Ordering::Relaxed);
        p.phase.store(PAIRED, Ordering::Release);
    }

    #[test]
    fn unrelated_settlements_leave_the_hold_armed_and_the_seconds_own_then_releases_it() {
        let p = Probe::new();
        paired(&p);
        let r = p
            .before_clear(EP, 0, None, RECEIVER_TID, u64::MAX, |p| {
                // Another caller on the same endpoint, the second on another endpoint, the first.
                for (n, (ep, tid)) in [(EP, OTHER), (EP + 1, SECOND), (EP, FIRST)]
                    .into_iter()
                    .enumerate()
                {
                    assert_eq!(
                        p.settled(ep, tid, Found::ReceiverNotClaimable, 9, 9),
                        Settled::Unrelated { n: n as u32 + 1 }
                    );
                    assert_eq!(
                        p.phase.load(Ordering::Acquire),
                        HELD,
                        "the hold stays armed"
                    );
                }
                assert_eq!(
                    p.settled(EP, SECOND, Found::ReceiverNotClaimable, 4, 7),
                    Settled::Matched
                );
                true
            })
            .unwrap();
        assert_eq!(r.failure, None);
        assert_eq!(r.unrelated_seen, 3);
        assert_eq!((r.unrelated_endpoint, r.unrelated_tid), (EP, OTHER));
        assert_eq!((r.record_index, r.record_generation), (4, 7));
    }

    #[test]
    fn an_unrelated_settlement_alone_never_releases_the_hold_it_times_out() {
        let p = Probe::new();
        paired(&p);
        let r = p
            .before_clear(EP, 0, None, RECEIVER_TID, 100_000, |p| {
                p.settled(EP, OTHER, Found::ReceiverNotClaimable, 9, 9);
                true
            })
            .unwrap();
        assert_eq!(r.failure, Some(Failure::SettleTimeout));
        assert_eq!((r.unrelated_seen, r.unrelated_tid), (1, OTHER));
        assert_eq!(r.found, None);
    }

    /// The negative control's shape (`nc-nr6-settle-unrelated`): an unrelated settlement with
    /// the hold up and the second withheld — the hold stays armed to its bound, and the second,
    /// waiting on two threads, is let go when the probe ends, never stranded.
    #[test]
    fn the_negative_control_leaves_the_hold_armed_to_its_bound_and_lets_the_second_go() {
        let p = Probe::new();
        let r = roles();
        let (released, second) = thread::scope(|s| {
            let second = s.spawn(|| p.at_admission(&r, EP, SECOND, 1, || None, u64::MAX, u64::MAX));
            let first = s.spawn(|| {
                while p.phase.load(Ordering::Acquire) != WAITING {
                    core::hint::spin_loop();
                }
                let a = p.at_admission(&r, EP, FIRST, 0, || Some(RECEIVER_TID), 0, 0);
                assert_eq!(a, Admission::FirstPaired { attempt: 1 });
                p.before_clear(EP, 0, None, RECEIVER_TID, 1_000_000, |p| {
                    let s = p.settled(EP, FIRST, Found::ReceiverNotClaimable, 0, 0);
                    assert_eq!(s, Settled::Unrelated { n: 1 });
                    false
                })
            });
            (first.join().unwrap(), second.join().unwrap())
        });
        let released = released.unwrap();
        assert_eq!(released.failure, Some(Failure::SettleTimeout));
        assert_eq!(
            (
                released.unrelated_seen,
                released.unrelated_tid,
                released.unrelated_endpoint
            ),
            (1, FIRST, EP)
        );
        assert_eq!(second, Admission::SecondAborted);
    }

    #[test]
    fn a_settlement_that_did_not_find_a_claimed_receiver_fails_the_probe() {
        let p = Probe::new();
        paired(&p);
        let r = p
            .before_clear(EP, 0, None, RECEIVER_TID, u64::MAX, |p| {
                p.settled(EP, SECOND, Found::ReceiverBlocked, 4, 7);
                true
            })
            .unwrap();
        assert_eq!(r.failure, Some(Failure::FoundMismatch));
        assert_eq!(r.found, Some(Found::ReceiverBlocked));
    }

    #[test]
    fn settlements_outside_the_hold_are_not_observed() {
        let p = Probe::new();
        paired(&p);
        assert_eq!(
            p.settled(EP, SECOND, Found::ReceiverNotClaimable, 4, 7),
            Settled::Ignored
        );
        assert_eq!(
            p.settled(EP, OTHER, Found::ReceiverNotClaimable, 4, 7),
            Settled::Ignored
        );
        assert_eq!(p.phase.load(Ordering::Acquire), PAIRED);
        assert_eq!(p.unrelated_seen.load(Ordering::Acquire), 0);
    }

    #[test]
    fn only_the_paired_firsts_delivery_on_its_cpu_to_its_receiver_holds() {
        let p = Probe::new();
        paired(&p);
        for (ep, cpu, waiter) in [
            (EP + 1, 0, RECEIVER_TID),
            (EP, 1, RECEIVER_TID),
            (EP, 0, 10003),
        ] {
            assert!(p.before_clear(ep, cpu, None, waiter, 0, |_| true).is_none());
        }
        assert_eq!(p.phase.load(Ordering::Acquire), PAIRED);
    }

    #[test]
    fn only_the_roles_on_their_cpus_arm_and_pair() {
        let p = Probe::new();
        let r = roles();
        // Undeclared callers, the second's parent and the first while nothing waits: not involved.
        for tid in [OTHER, PARENT, FIRST] {
            assert_eq!(
                p.at_admission(&r, EP, tid, 0, || Some(RECEIVER_TID), 0, 0),
                Admission::NotInvolved
            );
        }
        // The second on CPU 0 never arms (reported once).
        assert_eq!(
            p.at_admission(&r, EP, SECOND, 0, || None, 0, 0),
            Admission::WrongCpu {
                second: true,
                cpu: 0
            }
        );
        assert_eq!(
            p.at_admission(&r, EP, SECOND, 0, || None, 0, 0),
            Admission::NotInvolved
        );
        assert_eq!(p.phase.load(Ordering::Acquire), IDLE);
        assert_eq!(p.attempts.load(Ordering::Relaxed), 0);
        // On CPU 1 it arms, and with no first it gives the attempt up.
        assert_eq!(
            p.at_admission(&r, EP, SECOND, 1, || None, 10, 0),
            Admission::SecondUnpaired { attempt: 1 }
        );
        assert_eq!(p.phase.load(Ordering::Acquire), IDLE);
        // While the second waits: another endpoint, a blocked-receiver miss, an undeclared caller
        // and the first on CPU 1 never pair.
        p.endpoint.store(EP, Ordering::Relaxed);
        p.second.store(SECOND, Ordering::Relaxed);
        p.second_cpu.store(1, Ordering::Relaxed);
        p.phase.store(WAITING, Ordering::Release);
        assert_eq!(
            p.at_admission(&r, EP + 1, FIRST, 0, || Some(RECEIVER_TID), 0, 0),
            Admission::NotInvolved
        );
        assert_eq!(
            p.at_admission(&r, EP, FIRST, 0, || None, 0, 0),
            Admission::NotInvolved
        );
        assert_eq!(
            p.at_admission(&r, EP, OTHER, 0, || Some(RECEIVER_TID), 0, 0),
            Admission::NotInvolved
        );
        assert_eq!(
            p.at_admission(&r, EP, FIRST, 1, || Some(RECEIVER_TID), 0, 0),
            Admission::WrongCpu {
                second: false,
                cpu: 1
            }
        );
        assert_eq!(p.phase.load(Ordering::Acquire), WAITING);
        assert_eq!(
            p.at_admission(&r, EP, FIRST, 0, || Some(RECEIVER_TID), 0, 0),
            Admission::FirstPaired { attempt: 1 }
        );
        assert_eq!(p.phase.load(Ordering::Acquire), PAIRED);
        assert_eq!(
            (
                p.first.load(Ordering::Relaxed),
                p.first_cpu.load(Ordering::Relaxed),
                p.receiver.load(Ordering::Relaxed)
            ),
            (FIRST, 0, RECEIVER_TID)
        );
    }

    #[test]
    fn a_second_whose_claim_is_never_held_fails_the_probe() {
        let p = Probe::new();
        let r = roles();
        let a = thread::scope(|s| {
            let second = s.spawn(|| p.at_admission(&r, EP, SECOND, 1, || None, u64::MAX, 1000));
            while p.phase.load(Ordering::Acquire) != WAITING {
                core::hint::spin_loop();
            }
            // Paired, and the first's delivery never reaches its completion.
            assert_eq!(
                p.at_admission(&r, EP, FIRST, 0, || Some(RECEIVER_TID), 0, 0),
                Admission::FirstPaired { attempt: 1 }
            );
            second.join().unwrap()
        });
        assert_eq!(a, Admission::SecondTimedOut);
        assert_eq!(p.released(0).failure, Some(Failure::ClaimNotHeld));
    }

    #[test]
    fn pairing_attempts_are_bounded() {
        let p = Probe::new();
        let r = roles();
        for n in 1..=MAX_ATTEMPTS {
            assert_eq!(
                p.at_admission(&r, EP, SECOND, 1, || None, 0, 0),
                Admission::SecondUnpaired { attempt: n }
            );
        }
        assert_eq!(
            p.at_admission(&r, EP, SECOND, 1, || None, 0, 0),
            Admission::NotInvolved
        );
    }
}
