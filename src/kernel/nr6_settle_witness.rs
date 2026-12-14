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
//!   is untouched, and a home is never rewritten). Every NR 6 enters the direct lane, and the
//!   probe sits there, before the call consumes the receiver's acknowledgement
//!   ([`before_direct_admission`]). Each of the second's calls is observed there: its endpoint,
//!   its CPU, its task. The first pairs at one of its own calls only when both callers are
//!   verified and ready: the first on CPU 0; the second's last call to this same endpoint, on
//!   CPU 1; the endpoint's receiver blocked in its receive; and the second running or runnable,
//!   so not awaiting its own reply. Nobody waits to pair. A waiting caller would spin a CPU that
//!   the other caller's progress may need (pre-qual-3c: the second, spinning on CPU 1, starved
//!   VFS's own CPU-1 worker, so the first's reply, and its next call, never came). Once paired,
//!   the first proceeds and takes the production delivery, whichever lane production picks: it
//!   CLAIMS the blocked receive (the one token every delivery into a blocked receive takes). It
//!   holds right after that claim, before the receiver's waiter record is cleared: in the
//!   direct lane after step (4c) ([`after_direct_claim`]), in the queued lane before the
//!   completion clears the record ([`before_waiter_clear`]). The receive is genuinely claimed,
//!   the record is still present, and the hold names its site. The second's next call is
//!   checked at its entry (the paired endpoint, CPU 1) and waits there, briefly and bounded,
//!   until the hold is up. It then takes the production NR 6 path: it finds no acknowledgement,
//!   finds the receiver claimed, publishes on the queued lane, and is settled by the production
//!   settlement, which determines and reports what it found
//!   (`IPCCALL_QUEUED_SPLIT_SETTLED found=receiver_not_claimable`). The hold is released when
//!   THAT caller's settlement is observed: the second's TID, on its CPU, on the paired endpoint
//!   ([`on_settled`]). Any other settlement observed while the hold is up is recorded
//!   (`phase=unrelated`) and leaves the hold armed: it can neither release nor fail it. A
//!   pairing whose claim is never held is undone and logged (`phase=unpaired result=retry`). A
//!   timeout of the hold, a mismatched second call, or exhausted pairing attempts fail the probe.
//!   (Earlier forms of this witness: the first released its hold on a global count of
//!   settlements, which could not show which call released it; the next two made the second
//!   wait to pair.)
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

    /// The second's TID, once bound.
    pub(crate) fn second_tid(&self) -> Option<u64> {
        self.second.load(Ordering::Acquire).checked_sub(1)
    }
}

pub(crate) static ROLES: Roles = Roles::new();

// ── the claimed-receiver probe ──────────────────────────────────────────────────────────────

/// Bounds, in spin iterations: the paired second's wait, at its call, for the first's claim to be
/// held; the hold's wait for the second's settlement. Pairings per boot. Logged first-role calls
/// that could not pair.
pub(crate) const CLAIM_SPINS: u64 = 40_000_000;
pub(crate) const SETTLE_SPINS: u64 = 400_000_000;
pub(crate) const MAX_ATTEMPTS: u32 = 16;
const MAX_WAIT_LOGS: u32 = 32;
/// No call of the second observed yet.
const UNSEEN: usize = usize::MAX;

/// Probe phases. `IDLE → PAIRING → PAIRED → HELD → SETTLING → MATCHED → DONE`, or a failure
/// (`FAILED + Failure::code`) from `PAIRED`, `HELD` or `MATCHED`. A pairing whose claim is never
/// held goes back to `IDLE` (a retry) until the attempts are exhausted. `PAIRING` and `SETTLING`
/// are exclusive: one writer fills the identities, then publishes the next phase with `Release`.
const IDLE: u32 = 0;
const PAIRING: u32 = 1;
const PAIRED: u32 = 2;
const HELD: u32 = 3;
const SETTLING: u32 = 4;
const MATCHED: u32 = 5;
const DONE: u32 = 8;
const FAILED: u32 = 16;

/// What the second's settlement found (a [`crate::kernel::boot::WaiterAppearedState`], or a
/// settlement that reports no receiver state).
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
    /// Every pairing's claim went unheld: the attempts are exhausted.
    ClaimNotHeld,
    /// The hold waited its bound and the second's settlement never came.
    SettleTimeout,
    /// The second's settlement found something other than a claimed receiver.
    FoundMismatch,
    /// The second's paired call was on another endpoint or another CPU.
    SecondMismatch,
}

impl Failure {
    const fn code(self) -> u32 {
        match self {
            Failure::ClaimNotHeld => 1,
            Failure::SettleTimeout => 2,
            Failure::FoundMismatch => 3,
            Failure::SecondMismatch => 4,
        }
    }
    const fn from_code(code: u32) -> Option<Failure> {
        match code {
            1 => Some(Failure::ClaimNotHeld),
            2 => Some(Failure::SettleTimeout),
            3 => Some(Failure::FoundMismatch),
            4 => Some(Failure::SecondMismatch),
            _ => None,
        }
    }
    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Failure::ClaimNotHeld => "claim_not_held",
            Failure::SettleTimeout => "timeout",
            Failure::FoundMismatch => "found_mismatch",
            Failure::SecondMismatch => "second_mismatch",
        }
    }
}

/// Why a first-role call did not pair (no attempt is spent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitReason {
    /// No call of the second has been observed yet.
    SecondUnseen,
    /// The second's last observed call was to another endpoint, or on another CPU.
    SecondElsewhere,
    /// The second is not ready to call: it is blocked (awaiting its own reply, asleep, gone).
    SecondBusy,
    /// The endpoint's receiver is not blocked in its receive.
    ReceiverBusy,
}

impl WaitReason {
    pub(crate) const fn slug(self) -> &'static str {
        match self {
            WaitReason::SecondUnseen => "second_unseen",
            WaitReason::SecondElsewhere => "second_elsewhere",
            WaitReason::SecondBusy => "second_busy",
            WaitReason::ReceiverBusy => "receiver_busy",
        }
    }
}

/// What the probe made of one NR 6 at its direct-lane entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Admission {
    /// Not part of the probe.
    NotInvolved,
    /// The first role's caller on the wrong CPU: it never pairs (reported once).
    WrongCpu { cpu: u32 },
    /// The first role's call could not pair here.
    FirstWait(WaitReason),
    /// The first role's call paired (`attempt` counts from 1): it proceeds to its delivery.
    FirstPaired { attempt: u32 },
    /// The second's call while paired, released into its admission with the claim held.
    SecondReleased { attempt: u32 },
    /// The second's call while paired; the probe ended before it was released (the control
    /// withholds it), and it proceeds unheld.
    SecondAborted { attempt: u32 },
    /// The second's call while paired came to another endpoint or on another CPU: failed.
    SecondMismatch { endpoint: usize, cpu: u32 },
    /// The second's call while paired waited its bound and no claim was held: the pairing is
    /// undone (`exhausted`: the last attempt, and the probe failed).
    SecondUnpaired { attempt: u32, exhausted: bool },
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
    /// The paired second may enter its admission (set by the hold once it is up).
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
    /// The first role on the wrong CPU has been reported.
    refused: AtomicU32,
    /// The second's last observed call: its endpoint ([`UNSEEN`]: none), CPU and ASID.
    seen_endpoint: AtomicUsize,
    seen_cpu: AtomicU32,
    seen_asid: AtomicU32,
    /// First-role calls that could not pair, logged so far.
    wait_logs: AtomicU32,
    /// The paired second's queued-lane admission has been reported.
    queued_seen: AtomicU32,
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
            seen_endpoint: AtomicUsize::new(UNSEEN),
            seen_cpu: AtomicU32::new(u32::MAX),
            seen_asid: AtomicU32::new(0),
            wait_logs: AtomicU32::new(0),
            queued_seen: AtomicU32::new(0),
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

    /// The second's NR 6 on `cpu` to `endpoint`, its task in `asid`: what the first's pairing
    /// reads. Every call of the second is observed, at its direct-lane entry.
    pub(crate) fn observe_second(&self, endpoint: usize, cpu: u32, asid: u16) {
        self.seen_cpu.store(cpu, Ordering::Relaxed);
        self.seen_asid.store(u32::from(asid), Ordering::Relaxed);
        self.seen_endpoint.store(endpoint, Ordering::Release);
    }

    /// A first-role NR 6 on `cpu` to `endpoint`, at its direct-lane entry, before it consumes the
    /// receiver's acknowledgement. It pairs only on CPU 0, only when the second's last observed
    /// call was to this endpoint on CPU 1, the endpoint's receiver is blocked in its receive
    /// (`receiver_blocked`), and the second is ready to call (`second_ready(tid, asid)`: running
    /// or runnable, so not awaiting its own reply). Waiting is the second's, briefly, at its own
    /// call: no CPU the other caller needs is ever spun on while it still needs it.
    pub(crate) fn at_first(
        &self,
        roles: &Roles,
        endpoint: usize,
        tid: u64,
        cpu: u32,
        receiver_blocked: impl Fn() -> Option<u64>,
        second_ready: impl Fn(u64, u16) -> bool,
    ) -> Admission {
        if !roles.is_first(tid)
            || self.phase.load(Ordering::Acquire) != IDLE
            || self.attempts.load(Ordering::Relaxed) >= MAX_ATTEMPTS
        {
            return Admission::NotInvolved;
        }
        if cpu != FIRST_CPU {
            if self.refused.swap(1, Ordering::Relaxed) != 0 {
                return Admission::NotInvolved;
            }
            return Admission::WrongCpu { cpu };
        }
        let Some(second) = roles.second_tid() else {
            return Admission::FirstWait(WaitReason::SecondUnseen);
        };
        let seen = self.seen_endpoint.load(Ordering::Acquire);
        if seen == UNSEEN {
            return Admission::FirstWait(WaitReason::SecondUnseen);
        }
        let second_cpu = self.seen_cpu.load(Ordering::Relaxed);
        if seen != endpoint || second_cpu != SECOND_CPU {
            return Admission::FirstWait(WaitReason::SecondElsewhere);
        }
        let Some(receiver) = receiver_blocked() else {
            return Admission::FirstWait(WaitReason::ReceiverBusy);
        };
        if !second_ready(second, self.seen_asid.load(Ordering::Relaxed) as u16) {
            return Admission::FirstWait(WaitReason::SecondBusy);
        }
        if self
            .phase
            .compare_exchange(IDLE, PAIRING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Admission::NotInvolved;
        }
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed) + 1;
        self.endpoint.store(endpoint, Ordering::Relaxed);
        self.first.store(tid, Ordering::Relaxed);
        self.first_cpu.store(cpu, Ordering::Relaxed);
        self.second.store(second, Ordering::Relaxed);
        self.second_cpu.store(second_cpu, Ordering::Relaxed);
        self.receiver.store(receiver, Ordering::Relaxed);
        self.go.store(0, Ordering::Relaxed);
        self.phase.store(PAIRED, Ordering::Release);
        Admission::FirstPaired { attempt }
    }

    /// A second-role NR 6 on `cpu` to `endpoint`, at its direct-lane entry, after
    /// [`Self::observe_second`]. While a pairing is up, its call is checked (this endpoint,
    /// CPU 1) and waits until the hold lets it go, so it reads its admission only with the
    /// first's claim held. The wait for the claim is bounded; a pairing whose claim never comes
    /// is undone (a retry) until the attempts are exhausted.
    pub(crate) fn at_second(
        &self,
        roles: &Roles,
        endpoint: usize,
        tid: u64,
        cpu: u32,
        claim_spins: u64,
    ) -> Admission {
        if !roles.is_second(tid) {
            return Admission::NotInvolved;
        }
        let mut phase = self.phase.load(Ordering::Acquire);
        while phase == PAIRING {
            core::hint::spin_loop();
            phase = self.phase.load(Ordering::Acquire);
        }
        if phase != PAIRED && phase != HELD {
            return Admission::NotInvolved;
        }
        let attempt = self.attempts.load(Ordering::Relaxed);
        if endpoint != self.endpoint.load(Ordering::Relaxed) || cpu != SECOND_CPU {
            if !self.fail(PAIRED, Failure::SecondMismatch) {
                self.fail(HELD, Failure::SecondMismatch);
            }
            return Admission::SecondMismatch { endpoint, cpu };
        }
        let mut spins = 0u64;
        loop {
            if self.go.load(Ordering::Acquire) == 1 {
                return Admission::SecondReleased { attempt };
            }
            let phase = self.phase.load(Ordering::Acquire);
            if Self::terminal(phase) {
                return Admission::SecondAborted { attempt };
            }
            if phase == PAIRED && spins >= claim_spins {
                let exhausted = attempt >= MAX_ATTEMPTS;
                let next = if exhausted {
                    FAILED + Failure::ClaimNotHeld.code()
                } else {
                    IDLE
                };
                if self
                    .phase
                    .compare_exchange(PAIRED, next, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    return Admission::SecondUnpaired { attempt, exhausted };
                }
            }
            spins = spins.saturating_add(1);
            core::hint::spin_loop();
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

    /// A `WaiterAppeared` settlement of `tid`'s call on `cpu` to `endpoint` completed, finding
    /// `found`; `record` is that call's reply record. While the hold is up, only the paired
    /// second's settlement — its TID, on its CPU, on the paired endpoint — releases it; any other
    /// is recorded and leaves it armed.
    pub(crate) fn settled(
        &self,
        endpoint: usize,
        tid: u64,
        cpu: u32,
        found: Found,
        record_index: u64,
        record_generation: u64,
    ) -> Settled {
        if self.phase.load(Ordering::Acquire) != HELD {
            return Settled::Ignored;
        }
        if self.endpoint.load(Ordering::Relaxed) != endpoint
            || self.second.load(Ordering::Relaxed) != tid
            || self.second_cpu.load(Ordering::Relaxed) != cpu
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

    /// The paired second's queued-lane admission (once, while the hold is up): the evidence that
    /// the released call took the production queued lane.
    fn second_queued(&self, endpoint: usize, tid: u64) -> bool {
        self.phase.load(Ordering::Acquire) == HELD
            && self.go.load(Ordering::Acquire) == 1
            && self.second.load(Ordering::Relaxed) == tid
            && self.endpoint.load(Ordering::Relaxed) == endpoint
            && self.queued_seen.swap(1, Ordering::Relaxed) == 0
    }
}

pub(crate) static PROBE: Probe = Probe::new();

/// VFS-RING1 recovery diagnostic (pre-qual-4a's heap panic): the PT pool as the kernel heap sees
/// it, at `site`. `need` is the frames one revoke's delegation-link snapshot takes (header page
/// included), so `largest_run < need` or `heap_held + need > heap_budget` names the failure.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn note_heap_pool(site: &str, tag: u64) {
    // pre-qual-4d: a link-table snapshot site opens the fine-trace window (every large allocation
    // and free, whatever its size); the next reading closes it, after logging its own line.
    let opens = site.ends_with("_snapshot");
    if !opens {
        HEAP_FINE_TRACE.store(false, core::sync::atomic::Ordering::Relaxed);
    }
    let (free, largest, held, budget) = crate::kernel::frame_allocator::pt_pool_heap_view();
    crate::yarm_log!(
        "NR6_SETTLE_HEAP_POOL site={} tag={} free={} largest_run={} heap_held={} heap_budget={} need={}",
        site,
        tag,
        free,
        largest,
        held,
        budget,
        REVOKE_SNAPSHOT_FRAMES
    );
    if opens {
        HEAP_FINE_TRACE.store(true, core::sync::atomic::Ordering::Relaxed);
    }
}

/// pre-qual-4d: whether the fine-trace window is open (see [`note_heap_pool`]).
#[cfg(feature = "nr6-settle-witness")]
static HEAP_FINE_TRACE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// pre-qual-4d: the global allocator traces every large allocation and free while this is true.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn heap_fine_trace_open() -> bool {
    HEAP_FINE_TRACE.load(core::sync::atomic::Ordering::Relaxed)
}

/// Frames one revoke's snapshot of the delegation-link table takes from the pool: its payload
/// pages and the large allocation's header page.
#[cfg(feature = "nr6-settle-witness")]
const REVOKE_SNAPSHOT_FRAMES: usize = {
    let bytes = core::mem::size_of::<
        [Option<crate::kernel::boot::DelegatedCapabilityLink>;
            crate::kernel::boot::MAX_DELEGATED_CAPABILITY_LINKS],
    >();
    (bytes + 16).div_ceil(4096) + 1
};

/// Hook: `tid` logged `msg` (the debug-log call). A role declaration binds that role.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn observe_user_marker(tid: u64, msg: &str) {
    // VFS-RING1 recovery diagnostic: the pool at each of the witness's and the benchmark's own
    // milestones.
    if msg.starts_with("VR1_SETTLE_")
        || msg.starts_with("VS1_")
        || msg.starts_with("VP1_PHASE_")
        || msg.starts_with("VR1_")
    {
        note_heap_pool(msg.split(' ').next().unwrap_or(""), tid);
    }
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
/// uses: the receiver's TID if it is blocked in its recv-v2 receive there.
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

/// The second is ready to call: its task is running or runnable (not blocked awaiting its own
/// reply, asleep or gone).
#[cfg(feature = "nr6-settle-witness")]
fn second_ready(shared: &crate::runtime::SharedKernel, tid: u64, asid: u16) -> bool {
    use crate::kernel::task::TaskStatus;
    matches!(
        shared.task_incarnation_status_split_read(tid, crate::kernel::vm::Asid(asid)),
        Some(TaskStatus::Running | TaskStatus::Runnable)
    )
}

/// Hook: an NR 6 of `tid` on `cpu` to `endpoint_idx` in the direct lane, every check passed,
/// before it consumes the receiver's acknowledgement. Every NR 6 enters here: the second's calls
/// are observed (and, while paired, held until the claim is), and the first's are paired.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn before_direct_admission(
    shared: &crate::runtime::SharedKernel,
    endpoint_idx: usize,
    tid: u64,
    cpu: crate::kernel::scheduler::CpuId,
) {
    let cpu = u32::from(cpu.0);
    let p = &PROBE;
    if ROLES.is_second(tid) {
        p.observe_second(
            endpoint_idx,
            cpu,
            shared.task_asid_for_tid_split_read(tid) as u16,
        );
        match p.at_second(&ROLES, endpoint_idx, tid, cpu, CLAIM_SPINS) {
            Admission::SecondReleased { attempt } => {
                log_arrived(endpoint_idx, tid, cpu, attempt, "released")
            }
            Admission::SecondAborted { attempt } => {
                log_arrived(endpoint_idx, tid, cpu, attempt, "aborted")
            }
            Admission::SecondMismatch { endpoint, cpu } => crate::yarm_log!(
                "NR6_SETTLE_PROBE phase=second endpoint={} want_endpoint={} second={} cpu={} want_cpu={} result={}",
                endpoint,
                p.endpoint.load(Ordering::Relaxed),
                tid,
                cpu,
                SECOND_CPU,
                Failure::SecondMismatch.slug()
            ),
            Admission::SecondUnpaired { attempt, exhausted } => crate::yarm_log!(
                "NR6_SETTLE_PROBE phase=unpaired second={} attempt={} max={} reason={} result={}",
                tid,
                attempt,
                MAX_ATTEMPTS,
                Failure::ClaimNotHeld.slug(),
                if exhausted { "exhausted" } else { "retry" }
            ),
            _ => {}
        }
        return;
    }
    match p.at_first(
        &ROLES,
        endpoint_idx,
        tid,
        cpu,
        || receiver_blocked(shared, endpoint_idx),
        |t, a| second_ready(shared, t, a),
    ) {
        Admission::FirstPaired { attempt } => crate::yarm_log!(
            "NR6_SETTLE_PROBE phase=paired lane=direct endpoint={} first={} first_cpu={} second={} second_cpu={} second_endpoint={} receiver={} attempt={}",
            endpoint_idx,
            tid,
            cpu,
            p.second.load(Ordering::Relaxed),
            p.second_cpu.load(Ordering::Relaxed),
            p.seen_endpoint.load(Ordering::Relaxed),
            p.receiver.load(Ordering::Relaxed),
            attempt
        ),
        Admission::FirstWait(why)
            if p.wait_logs.fetch_add(1, Ordering::Relaxed) < MAX_WAIT_LOGS =>
        {
            crate::yarm_log!(
                "NR6_SETTLE_PROBE phase=wait first={} endpoint={} reason={}",
                tid,
                endpoint_idx,
                why.slug()
            )
        }
        Admission::WrongCpu { cpu } => crate::yarm_log!(
            "NR6_SETTLE_PROBE phase=refused role=first tid={} cpu={} want_cpu={} result=wrong_cpu",
            tid,
            cpu,
            FIRST_CPU
        ),
        _ => {}
    }
}

#[cfg(feature = "nr6-settle-witness")]
fn log_arrived(endpoint_idx: usize, tid: u64, cpu: u32, attempt: u32, result: &str) {
    crate::yarm_log!(
        "NR6_SETTLE_PROBE phase=arrived lane=direct endpoint={} second={} cpu={} attempt={} result={}",
        endpoint_idx,
        tid,
        cpu,
        attempt,
        result
    );
}

/// Hook: a queued-lane NR 6 admission of `tid` on `cpu` to `endpoint_idx`, before its admission
/// read. The released second's call reports that it reached the queued lane.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn before_admission(
    _shared: &crate::runtime::SharedKernel,
    endpoint_idx: usize,
    tid: u64,
    cpu: crate::kernel::scheduler::CpuId,
) {
    if PROBE.second_queued(endpoint_idx, tid) {
        crate::yarm_log!(
            "NR6_SETTLE_PROBE phase=queued endpoint={} second={} cpu={}",
            endpoint_idx,
            tid,
            cpu.0
        );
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
            if let Settled::Unrelated { n } = p.settled(endpoint_idx, first, cpu, f, 0, 0) {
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
    // Two lines, each under the console's line limit (`printk::PRB_MSG_MAX`, 192 bytes) even with
    // 10-digit TIDs: one line of all these fields was cut off there (pre-qual-3e), losing its
    // `result`. The detail is the holding CPU's next probe line.
    crate::yarm_log!(
        "NR6_SETTLE_PROBE phase=released site={} endpoint={} first={} second={} receiver={} found={} result={}",
        site,
        r.endpoint,
        r.first,
        r.second,
        r.receiver,
        Found::slug(r.found),
        r.failure.map_or("matched", Failure::slug)
    );
    crate::yarm_log!(
        "NR6_SETTLE_PROBE phase=release_detail record_index={} record_generation={} spins={} unrelated_seen={} unrelated_tid={} unrelated_endpoint={}",
        r.record_index,
        r.record_generation,
        r.spins,
        r.unrelated_seen,
        r.unrelated_tid,
        r.unrelated_endpoint
    );
}

/// Hook: a `WaiterAppeared` settlement of `tid`'s call on `cpu` to `endpoint_idx` completed.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn on_settled(
    endpoint_idx: usize,
    tid: u64,
    cpu: crate::kernel::scheduler::CpuId,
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
        u32::from(cpu.0),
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
    //! the second's readiness, the CPU and the settlement through to exactly these transitions.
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
    const ASID: u16 = 14;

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

    fn blocked() -> Option<u64> {
        Some(RECEIVER_TID)
    }

    fn ready(tid: u64, asid: u16) -> bool {
        assert_eq!(
            (tid, asid),
            (SECOND, ASID),
            "readiness is asked of the second's incarnation"
        );
        true
    }

    /// The first pairs on CPU 0, having seen the second's last call on CPU 1 to EP.
    fn pair(p: &Probe, r: &Roles) -> u32 {
        p.observe_second(EP, 1, ASID);
        match p.at_first(r, EP, FIRST, 0, blocked, ready) {
            Admission::FirstPaired { attempt } => attempt,
            other => panic!("did not pair: {other:?}"),
        }
    }

    #[test]
    fn roles_bind_once_from_their_declarations_and_only_the_parents_first_thread_is_second() {
        let r = Roles::new();
        assert_eq!(r.declare(FIRST, "NR6_SETTLE_ROLE role=first "), None);
        assert_eq!(r.declare(FIRST, "VP1_CLIENT_READY idx=0"), None);
        assert!(!r.adopt_thread(PARENT, SECOND), "no parent declared yet");
        assert_eq!(r.second_tid(), None);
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
        assert_eq!(r.second_tid(), Some(SECOND));
    }

    /// The whole operation on two threads: the first pairs, the second's call waits at its entry
    /// until the claim is held, is released into its admission and settled — and the hold
    /// releases on THAT settlement and on nothing earlier.
    #[test]
    fn the_paired_seconds_settlement_and_only_it_releases_the_held_claim() {
        let p = Probe::new();
        let r = roles();
        assert_eq!(pair(&p, &r), 1);
        let claimed = AtomicBool::new(false);
        let released = thread::scope(|s| {
            let second = s.spawn(|| {
                let a = p.at_second(&r, EP, SECOND, 1, u64::MAX);
                assert_eq!(a, Admission::SecondReleased { attempt: 1 });
                // Released only once the claim is held.
                assert!(claimed.load(Ordering::Acquire));
                assert_eq!(p.phase.load(Ordering::Acquire), HELD);
                assert!(p.second_queued(EP, SECOND));
                assert!(!p.second_queued(EP, SECOND), "reported once");
                assert_eq!(
                    p.settled(EP, SECOND, 1, Found::ReceiverNotClaimable, 4, 7),
                    Settled::Matched
                );
            });
            let first = s.spawn(|| {
                // The production delivery claims the receive, then holds right after.
                claimed.store(true, Ordering::Release);
                p.before_clear(EP, 0, Some(FIRST), RECEIVER_TID, u64::MAX, |_| true)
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
        // One operation per boot: nothing pairs again.
        assert_eq!(
            p.at_first(&r, EP, FIRST, 0, blocked, ready),
            Admission::NotInvolved
        );
    }

    /// The first pairs only on CPU 0, with the second's last call observed on CPU 1 to the same
    /// endpoint, the receiver blocked and the second ready; each miss spends no attempt.
    #[test]
    fn the_first_pairs_only_with_both_callers_verified_and_the_second_ready() {
        let p = Probe::new();
        let r = roles();
        for tid in [OTHER, PARENT, SECOND] {
            assert_eq!(
                p.at_first(&r, EP, tid, 0, blocked, ready),
                Admission::NotInvolved
            );
        }
        assert_eq!(
            p.at_first(&r, EP, FIRST, 0, blocked, ready),
            Admission::FirstWait(WaitReason::SecondUnseen)
        );
        p.observe_second(EP + 1, 1, ASID);
        assert_eq!(
            p.at_first(&r, EP, FIRST, 0, blocked, ready),
            Admission::FirstWait(WaitReason::SecondElsewhere)
        );
        p.observe_second(EP, 0, ASID);
        assert_eq!(
            p.at_first(&r, EP, FIRST, 0, blocked, ready),
            Admission::FirstWait(WaitReason::SecondElsewhere)
        );
        p.observe_second(EP, 1, ASID);
        assert_eq!(
            p.at_first(&r, EP, FIRST, 0, || None, ready),
            Admission::FirstWait(WaitReason::ReceiverBusy)
        );
        assert_eq!(
            p.at_first(&r, EP, FIRST, 0, blocked, |_, _| false),
            Admission::FirstWait(WaitReason::SecondBusy)
        );
        assert_eq!(
            p.at_first(&r, EP, FIRST, 1, blocked, ready),
            Admission::WrongCpu { cpu: 1 }
        );
        assert_eq!(
            p.at_first(&r, EP, FIRST, 1, blocked, ready),
            Admission::NotInvolved,
            "reported once"
        );
        assert_eq!(p.phase.load(Ordering::Acquire), IDLE);
        assert_eq!(p.attempts.load(Ordering::Relaxed), 0);
        assert_eq!(
            p.at_first(&r, EP, FIRST, 0, blocked, ready),
            Admission::FirstPaired { attempt: 1 }
        );
        assert_eq!(p.phase.load(Ordering::Acquire), PAIRED);
        assert_eq!(
            (
                p.second.load(Ordering::Relaxed),
                p.second_cpu.load(Ordering::Relaxed)
            ),
            (SECOND, 1)
        );
    }

    /// The second's paired call on another endpoint or CPU fails the probe; the second's calls
    /// while nothing is paired, and other callers, are not held.
    #[test]
    fn the_seconds_paired_call_must_be_on_its_endpoint_and_cpu() {
        let r = roles();
        let p = Probe::new();
        assert_eq!(
            p.at_second(&r, EP, SECOND, 1, 0),
            Admission::NotInvolved,
            "nothing paired"
        );
        pair(&p, &r);
        assert_eq!(p.at_second(&r, EP, OTHER, 1, 0), Admission::NotInvolved);
        assert_eq!(
            p.at_second(&r, EP + 1, SECOND, 1, 0),
            Admission::SecondMismatch {
                endpoint: EP + 1,
                cpu: 1
            }
        );
        assert_eq!(
            Probe::failure_of(p.phase.load(Ordering::Acquire)),
            Some(Failure::SecondMismatch)
        );
        let p = Probe::new();
        pair(&p, &r);
        assert_eq!(
            p.at_second(&r, EP, SECOND, 0, 0),
            Admission::SecondMismatch {
                endpoint: EP,
                cpu: 0
            }
        );
        // A first whose pairing failed never holds.
        assert!(
            p.before_clear(EP, 0, Some(FIRST), RECEIVER_TID, 0, |_| true)
                .is_none()
        );
    }

    /// A pairing whose claim never comes is undone (logged as a retry), the next pairs again,
    /// and the last attempt fails the probe.
    #[test]
    fn an_unheld_pairing_is_retried_until_the_attempts_are_exhausted() {
        let r = roles();
        let p = Probe::new();
        for attempt in 1..MAX_ATTEMPTS {
            assert_eq!(pair(&p, &r), attempt);
            assert_eq!(
                p.at_second(&r, EP, SECOND, 1, 10),
                Admission::SecondUnpaired {
                    attempt,
                    exhausted: false
                }
            );
            assert_eq!(p.phase.load(Ordering::Acquire), IDLE);
        }
        assert_eq!(pair(&p, &r), MAX_ATTEMPTS);
        assert_eq!(
            p.at_second(&r, EP, SECOND, 1, 10),
            Admission::SecondUnpaired {
                attempt: MAX_ATTEMPTS,
                exhausted: true
            }
        );
        assert_eq!(
            Probe::failure_of(p.phase.load(Ordering::Acquire)),
            Some(Failure::ClaimNotHeld)
        );
        assert_eq!(
            p.at_first(&r, EP, FIRST, 0, blocked, ready),
            Admission::NotInvolved
        );
    }

    /// The direct and the queued claim sites hold alike; the direct site also checks the caller.
    #[test]
    fn only_the_paired_firsts_claim_on_its_cpu_to_its_receiver_holds() {
        let r = roles();
        let p = Probe::new();
        pair(&p, &r);
        for (ep, cpu, caller, waiter) in [
            (EP + 1, 0, None, RECEIVER_TID),
            (EP, 1, None, RECEIVER_TID),
            (EP, 0, None, 10003),
            (EP, 0, Some(OTHER), RECEIVER_TID),
        ] {
            assert!(
                p.before_clear(ep, cpu, caller, waiter, 0, |_| true)
                    .is_none()
            );
        }
        assert_eq!(p.phase.load(Ordering::Acquire), PAIRED);
    }

    /// Unrelated settlements while the hold is up — another caller, the second on another CPU,
    /// the second on another endpoint — are recorded and leave the hold armed; the second's own
    /// settlement then releases it.
    #[test]
    fn unrelated_settlements_leave_the_hold_armed_until_the_seconds_own() {
        let r = roles();
        let p = Probe::new();
        pair(&p, &r);
        let rel = p
            .before_clear(EP, 0, Some(FIRST), RECEIVER_TID, u64::MAX, |p| {
                for (ep, tid, cpu) in [(EP, OTHER, 0), (EP, SECOND, 0), (EP + 1, SECOND, 1)] {
                    assert!(matches!(
                        p.settled(ep, tid, cpu, Found::ReceiverNotClaimable, 9, 9),
                        Settled::Unrelated { .. }
                    ));
                    assert_eq!(p.phase.load(Ordering::Acquire), HELD, "still armed");
                }
                assert_eq!(
                    p.settled(EP, SECOND, 1, Found::ReceiverNotClaimable, 4, 7),
                    Settled::Matched
                );
                true
            })
            .unwrap();
        assert_eq!(rel.failure, None);
        assert_eq!(rel.unrelated_seen, 3);
        assert_eq!((rel.unrelated_endpoint, rel.unrelated_tid), (EP, OTHER));
        assert_eq!((rel.record_index, rel.record_generation), (4, 7));
    }

    #[test]
    fn an_unrelated_settlement_alone_never_releases_the_hold_it_times_out() {
        let r = roles();
        let p = Probe::new();
        pair(&p, &r);
        let rel = p
            .before_clear(EP, 0, Some(FIRST), RECEIVER_TID, 100_000, |p| {
                p.settled(EP, OTHER, 0, Found::ReceiverNotClaimable, 9, 9);
                true
            })
            .unwrap();
        assert_eq!(rel.failure, Some(Failure::SettleTimeout));
        assert_eq!((rel.unrelated_seen, rel.unrelated_tid), (1, OTHER));
        assert_eq!(rel.found, None);
    }

    /// The negative control's shape (`nc-nr6-settle-unrelated`): an unrelated settlement with
    /// the hold up and the second withheld at its call — the hold stays armed to its bound, and
    /// the second is let go when the probe ends, never stranded.
    #[test]
    fn the_negative_control_leaves_the_hold_armed_to_its_bound_and_lets_the_second_go() {
        let r = roles();
        let p = Probe::new();
        pair(&p, &r);
        let (released, second) = thread::scope(|s| {
            let second = s.spawn(|| {
                while p.phase.load(Ordering::Acquire) != HELD {
                    core::hint::spin_loop();
                }
                p.at_second(&r, EP, SECOND, 1, u64::MAX)
            });
            let first = s.spawn(|| {
                p.before_clear(EP, 0, Some(FIRST), RECEIVER_TID, 1_000_000, |p| {
                    let s = p.settled(EP, FIRST, 0, Found::ReceiverNotClaimable, 0, 0);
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
        assert_eq!(second, Admission::SecondAborted { attempt: 1 });
    }

    #[test]
    fn a_settlement_that_did_not_find_a_claimed_receiver_fails_the_probe() {
        let r = roles();
        let p = Probe::new();
        pair(&p, &r);
        let rel = p
            .before_clear(EP, 0, None, RECEIVER_TID, u64::MAX, |p| {
                p.settled(EP, SECOND, 1, Found::ReceiverBlocked, 4, 7);
                true
            })
            .unwrap();
        assert_eq!(rel.failure, Some(Failure::FoundMismatch));
        assert_eq!(rel.found, Some(Found::ReceiverBlocked));
    }

    #[test]
    fn settlements_outside_the_hold_are_not_observed() {
        let r = roles();
        let p = Probe::new();
        pair(&p, &r);
        for tid in [SECOND, OTHER] {
            assert_eq!(
                p.settled(EP, tid, 1, Found::ReceiverNotClaimable, 4, 7),
                Settled::Ignored
            );
        }
        assert_eq!(p.phase.load(Ordering::Acquire), PAIRED);
        assert_eq!(p.unrelated_seen.load(Ordering::Acquire), 0);
        assert!(!p.second_queued(EP, SECOND), "not while unheld");
    }
}
