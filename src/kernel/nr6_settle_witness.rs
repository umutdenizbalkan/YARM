// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VR1-F2 (VFS-RING1 recovery) — the directed live interleaving for NR 6's queued-lane
//! settlement. Default-off: built only with `nr6-settle-witness` (and, for its pure state
//! machine, into the hosted tests). It changes no decision of the lane; it only WAITS, bounded,
//! with no lock held, so that the two states the settlement exists for are reached on purpose
//! rather than by placement luck (VFS-RING1 Z2 reached them by timing alone).
//!
//! * **Claimed receiver** — the [`Probe`], one identified operation per boot. Two NR 6 callers of
//!   one endpoint, on two CPUs, are paired at their admission, BEFORE either reads it
//!   ([`before_admission`]). The first (`first`) arrives while the endpoint's receiver is blocked
//!   in its receive, on an endpoint more than one caller has used, and waits — bounded — for a
//!   second caller of that endpoint on another CPU. Once paired, the first proceeds alone and
//!   takes the production delivery: it CLAIMS the blocked receive. Its completion, about to clear
//!   the receiver's waiter record, holds there ([`before_waiter_clear`]): the receive is genuinely
//!   claimed and the record still present. Only then is the second released into its own
//!   admission; it takes the production NR 6 path, finds the receiver claimed, publishes on the
//!   queued lane and is settled by the production settlement, which determines and reports what
//!   it found (`IPCCALL_QUEUED_SPLIT_SETTLED found=receiver_not_claimable`). The hold is released
//!   when THAT caller's settlement — its endpoint, its TID — is observed ([`note_settled`]). A
//!   timeout, or any other call settling while the hold is up, fails the probe: an unrelated
//!   settlement can never release it (the previous witness released on a global count).
//!   An attempt that finds no partner in its bound holds nothing yet and is abandoned; the
//!   identified operation is the first attempt that pairs.
//! * **Receiver blocking** (`kind=blocked`). An NR 6 caller whose admission read finds no waiter,
//!   while that endpoint's last-seen receiver ([`note_receiver`]) is current on, or queued on,
//!   another CPU — holds ([`before_publication`]) until a receiver has published itself on the
//!   endpoint, or the bound expires, so its publication finds the receiver (`WaiterAppeared`) and
//!   the settlement finds it blocked (`found=receiver_blocked`).
//! * **Directed placement.** Both states need two CPUs. The witness image rotates balanced
//!   placement strictly over the eligible CPUs, ignoring load
//!   (`SchedDomain::balanced_choice_and_note`), so participants are spread by construction; each
//!   boot's actual placement is read from its log, not assumed.
//!
//! Every wait is a spin on atomics with no lock held, bounded in iterations. The probe prints
//! `NR6_SETTLE_PROBE phase=…` lines (paired, held, released, or a failure); a blocking hold prints
//! one `NR6_SETTLE_WITNESS_HOLD kind=blocked` line with its outcome.
//!
//! Negative control `nc-nr6-settle-unrelated` (never in a product build): with the hold up and
//! BEFORE the second is released, the hold feeds the settlement observer a settlement of another
//! call (the first caller's identity, same endpoint) — exactly the event the previous witness's
//! global count accepted. The probe must fail with `result=unrelated`, and the grader with it.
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

// ── the claimed-receiver probe ──────────────────────────────────────────────────────────────

/// Bounds, in spin iterations: one pairing attempt; the second's wait for the held claim; the
/// hold's wait for the second's settlement. Pairing attempts per boot.
pub(crate) const PAIR_SPINS: u64 = 4_000_000;
pub(crate) const CLAIM_SPINS: u64 = 40_000_000;
pub(crate) const SETTLE_SPINS: u64 = 40_000_000;
pub(crate) const MAX_ATTEMPTS: u32 = 256;

/// Probe phases. `IDLE → ARMING → WAITING → PAIRING → PAIRED → HELD → SETTLING → MATCHED → DONE`,
/// or a failure (`FAILED + Failure::code`) from `PAIRED`, `HELD`/`SETTLING` or `MATCHED`; an
/// unpaired `WAITING` returns to `IDLE`. `ARMING`, `PAIRING` and `SETTLING` are exclusive: one
/// writer fills the identities, then publishes the next phase with `Release`.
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
    /// Another call settled while the hold was up.
    Unrelated,
    /// The second's settlement found something other than a claimed receiver.
    FoundMismatch,
}

impl Failure {
    const fn code(self) -> u32 {
        match self {
            Failure::ClaimNotHeld => 1,
            Failure::SettleTimeout => 2,
            Failure::Unrelated => 3,
            Failure::FoundMismatch => 4,
        }
    }
    const fn from_code(code: u32) -> Option<Failure> {
        match code {
            1 => Some(Failure::ClaimNotHeld),
            2 => Some(Failure::SettleTimeout),
            3 => Some(Failure::Unrelated),
            4 => Some(Failure::FoundMismatch),
            _ => None,
        }
    }
    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Failure::ClaimNotHeld => "claim_not_held",
            Failure::SettleTimeout => "timeout",
            Failure::Unrelated => "unrelated",
            Failure::FoundMismatch => "found_mismatch",
        }
    }
}

/// What [`Probe::at_admission`] made of one NR 6 admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Admission {
    /// Not part of the probe.
    NotInvolved,
    /// This caller is the first, and a second has paired with it (`attempt` counts from 1).
    FirstPaired { attempt: u32 },
    /// This caller waited as the first and no second came; nothing is held and the probe is idle.
    FirstUnpaired { attempt: u32 },
    /// This caller is the second, released into its admission while the first holds the claim.
    SecondReleased,
    /// This caller is the second and the first never held a claim in the bound (probe failed).
    SecondTimedOut,
    /// This caller is the second and the probe ended (failed) before it was released.
    SecondAborted,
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
    unrelated_tid: AtomicU64,
    unrelated_endpoint: AtomicUsize,
    /// Per endpoint, the last NR 6 caller seen at admission (TID plus one), and whether a second,
    /// distinct caller has been seen (bit `i % 64` of word `i / 64`).
    last_caller: [AtomicU64; ENDPOINTS],
    multi: [AtomicU64; ENDPOINTS / 64],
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
            unrelated_tid: AtomicU64::new(0),
            unrelated_endpoint: AtomicUsize::new(0),
            last_caller: [const { AtomicU64::new(0) }; ENDPOINTS],
            multi: [const { AtomicU64::new(0) }; ENDPOINTS / 64],
        }
    }

    /// Records `tid` as a caller of `endpoint`; true once two distinct callers have been seen.
    fn note_caller(&self, endpoint: usize, tid: u64) -> bool {
        let (Some(last), Some(word)) = (
            self.last_caller.get(endpoint),
            self.multi.get(endpoint / 64),
        ) else {
            return false;
        };
        let bit = 1u64 << (endpoint % 64);
        let prev = last.swap(tid + 1, Ordering::Relaxed);
        if prev != 0 && prev != tid + 1 {
            word.fetch_or(bit, Ordering::Relaxed);
        }
        word.load(Ordering::Relaxed) & bit != 0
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

    /// One NR 6 admission of `tid` on `cpu` to `endpoint`, BEFORE its admission read.
    /// `receiver_blocked` reads the live admission: the receiver's TID if it is blocked in its
    /// receive there. `pair_spins` / `claim_spins` bound the two waits taken here.
    pub(crate) fn at_admission(
        &self,
        endpoint: usize,
        tid: u64,
        cpu: u32,
        receiver_blocked: impl Fn() -> Option<u64>,
        pair_spins: u64,
        claim_spins: u64,
    ) -> Admission {
        let multi = self.note_caller(endpoint, tid);
        match self.phase.load(Ordering::Acquire) {
            IDLE if multi => self.as_first(endpoint, tid, cpu, receiver_blocked, pair_spins),
            WAITING => self.as_second(endpoint, tid, cpu, claim_spins),
            _ => Admission::NotInvolved,
        }
    }

    fn as_first(
        &self,
        endpoint: usize,
        tid: u64,
        cpu: u32,
        receiver_blocked: impl Fn() -> Option<u64>,
        pair_spins: u64,
    ) -> Admission {
        if self.attempts.load(Ordering::Relaxed) >= MAX_ATTEMPTS {
            return Admission::NotInvolved;
        }
        let Some(receiver) = receiver_blocked() else {
            return Admission::NotInvolved;
        };
        if self
            .phase
            .compare_exchange(IDLE, ARMING, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return Admission::NotInvolved;
        }
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed) + 1;
        self.endpoint.store(endpoint, Ordering::Relaxed);
        self.first.store(tid, Ordering::Relaxed);
        self.first_cpu.store(cpu, Ordering::Relaxed);
        self.receiver.store(receiver, Ordering::Relaxed);
        self.phase.store(WAITING, Ordering::Release);
        let mut spins = 0u64;
        loop {
            match self.phase.load(Ordering::Acquire) {
                PAIRED => return Admission::FirstPaired { attempt },
                // A second is writing its identity: it finishes without waiting on us.
                PAIRING => {}
                _ if spins >= pair_spins => {
                    if self
                        .phase
                        .compare_exchange(WAITING, IDLE, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        return Admission::FirstUnpaired { attempt };
                    }
                }
                _ => {}
            }
            spins = spins.saturating_add(1);
            core::hint::spin_loop();
        }
    }

    fn as_second(&self, endpoint: usize, tid: u64, cpu: u32, claim_spins: u64) -> Admission {
        if self.endpoint.load(Ordering::Relaxed) != endpoint
            || self.first.load(Ordering::Relaxed) == tid
            || self.first_cpu.load(Ordering::Relaxed) == cpu
        {
            return Admission::NotInvolved;
        }
        if self
            .phase
            .compare_exchange(WAITING, PAIRING, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return Admission::NotInvolved;
        }
        self.second.store(tid, Ordering::Relaxed);
        self.second_cpu.store(cpu, Ordering::Relaxed);
        self.phase.store(PAIRED, Ordering::Release);
        let mut spins = 0u64;
        loop {
            if self.go.load(Ordering::Acquire) == 1 {
                return Admission::SecondReleased;
            }
            let phase = self.phase.load(Ordering::Acquire);
            if Self::terminal(phase) {
                return Admission::SecondAborted;
            }
            if spins >= claim_spins {
                return if self.fail(PAIRED, Failure::ClaimNotHeld) {
                    Admission::SecondTimedOut
                } else {
                    // The hold went up at the bound: take it.
                    continue;
                };
            }
            spins += 1;
            core::hint::spin_loop();
        }
    }

    /// The first's delivery completion on `cpu`, about to clear `waiter_tid`'s waiter record on
    /// `endpoint`: if this is the paired first's delivery, hold until the second's settlement is
    /// observed (or the bound, or an unrelated settlement). `inject_unrelated` is the negative
    /// control. `None`: not the probe's delivery.
    pub(crate) fn before_clear(
        &self,
        endpoint: usize,
        cpu: u32,
        waiter_tid: u64,
        inject_unrelated: bool,
        settle_spins: u64,
        on_held: impl FnOnce(&Self),
    ) -> Option<Released> {
        if self.phase.load(Ordering::Acquire) != PAIRED
            || self.endpoint.load(Ordering::Relaxed) != endpoint
            || self.first_cpu.load(Ordering::Relaxed) != cpu
            || self.receiver.load(Ordering::Relaxed) != waiter_tid
        {
            return None;
        }
        self.phase
            .compare_exchange(PAIRED, HELD, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        on_held(self);
        if inject_unrelated {
            self.settled(
                endpoint,
                self.first.load(Ordering::Relaxed),
                Found::Other,
                0,
                0,
            );
        }
        self.go.store(1, Ordering::Release);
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
                // A settlement is being recorded: its verdict follows.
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
    /// `record` is that call's reply record. Only the paired second's settlement, while the hold
    /// is up, matches; any other settlement then fails the probe.
    pub(crate) fn settled(
        &self,
        endpoint: usize,
        tid: u64,
        found: Found,
        record_index: u64,
        record_generation: u64,
    ) {
        // The first settlement observed while the hold is up decides; later ones see a phase
        // other than `HELD` and change nothing.
        if self
            .phase
            .compare_exchange(HELD, SETTLING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        if self.endpoint.load(Ordering::Relaxed) == endpoint
            && self.second.load(Ordering::Relaxed) == tid
        {
            self.found.store(found.code(), Ordering::Relaxed);
            self.record_index.store(record_index, Ordering::Relaxed);
            self.record_generation
                .store(record_generation, Ordering::Relaxed);
            self.phase.store(MATCHED, Ordering::Release);
        } else {
            self.unrelated_tid.store(tid, Ordering::Relaxed);
            self.unrelated_endpoint.store(endpoint, Ordering::Relaxed);
            self.phase
                .store(FAILED + Failure::Unrelated.code(), Ordering::Release);
        }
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
            unrelated_tid: self.unrelated_tid.load(Ordering::Relaxed),
            unrelated_endpoint: self.unrelated_endpoint.load(Ordering::Relaxed),
        }
    }
}

pub(crate) static PROBE: Probe = Probe::new();

/// Hook: an NR 6 admission of `tid` on `cpu` to `endpoint_idx`, before its admission read.
/// The probe reads the live admission through the same lock-free split read the lane uses next.
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn before_admission(
    shared: &crate::runtime::SharedKernel,
    endpoint_idx: usize,
    tid: u64,
    cpu: crate::kernel::scheduler::CpuId,
) {
    use crate::kernel::boot::EndpointSendAdmission;
    let receiver_blocked = || match shared.endpoint_send_admission_split_read(endpoint_idx) {
        EndpointSendAdmission::ReceiverWaiter(w) => shared
            .is_task_recv_v2_blocked_split_read(w.tid.0)
            .then_some(w.tid.0),
        _ => None,
    };
    let p = &PROBE;
    match p.at_admission(
        endpoint_idx,
        tid,
        u32::from(cpu.0),
        receiver_blocked,
        PAIR_SPINS,
        CLAIM_SPINS,
    ) {
        Admission::FirstPaired { attempt } => crate::yarm_log!(
            "NR6_SETTLE_PROBE phase=paired endpoint={} first={} first_cpu={} second={} second_cpu={} receiver={} attempt={}",
            endpoint_idx,
            tid,
            cpu.0,
            p.second.load(Ordering::Relaxed),
            p.second_cpu.load(Ordering::Relaxed),
            p.receiver.load(Ordering::Relaxed),
            attempt
        ),
        Admission::FirstUnpaired { attempt } if attempt == MAX_ATTEMPTS => crate::yarm_log!(
            "NR6_SETTLE_PROBE phase=unpaired attempts={} result=exhausted",
            attempt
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

/// Hook: a blocked-waiter delivery's completion on `cpu` is about to clear `waiter_tid`'s
/// waiter record on `endpoint_idx` (no lock held).
#[cfg(feature = "nr6-settle-witness")]
pub(crate) fn before_waiter_clear(
    endpoint_idx: usize,
    cpu: crate::kernel::scheduler::CpuId,
    waiter_tid: u64,
) {
    let held = |p: &Probe| {
        crate::yarm_log!(
            "NR6_SETTLE_PROBE phase=held endpoint={} first={} second={} receiver={}",
            endpoint_idx,
            p.first.load(Ordering::Relaxed),
            p.second.load(Ordering::Relaxed),
            waiter_tid
        );
    };
    let inject = cfg!(feature = "nc-nr6-settle-unrelated");
    let cpu = u32::from(cpu.0);
    let Some(r) = PROBE.before_clear(endpoint_idx, cpu, waiter_tid, inject, SETTLE_SPINS, held)
    else {
        return;
    };
    crate::yarm_log!(
        "NR6_SETTLE_PROBE phase=released endpoint={} first={} second={} receiver={} found={} record_index={} record_generation={} spins={} unrelated_tid={} unrelated_endpoint={} result={}",
        r.endpoint,
        r.first,
        r.second,
        r.receiver,
        Found::slug(r.found),
        r.record_index,
        r.record_generation,
        r.spins,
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
    PROBE.settled(
        endpoint_idx,
        tid,
        found,
        record_index as u64,
        record_generation,
    );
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
    const SECOND: u64 = 10013;
    const RECEIVER_TID: u64 = 10002;

    /// Two distinct callers seen on `EP`, so a first may arm there.
    fn contended(p: &Probe) {
        for t in [FIRST, SECOND] {
            assert_eq!(
                p.at_admission(EP, t, 0, || None, 0, 0),
                Admission::NotInvolved
            );
        }
    }

    /// The whole operation on two threads: pairing, the held claim, the second released into its
    /// admission and settled — the hold releases on THAT settlement and on nothing earlier.
    #[test]
    fn the_paired_seconds_settlement_and_only_it_releases_the_held_claim() {
        let p = Probe::new();
        contended(&p);
        let claimed = AtomicBool::new(false);
        let released = thread::scope(|s| {
            let first = s.spawn(|| {
                let a = p.at_admission(EP, FIRST, 0, || Some(RECEIVER_TID), u64::MAX, 0);
                assert_eq!(a, Admission::FirstPaired { attempt: 1 });
                // The production delivery claims the receive, then its completion holds.
                claimed.store(true, Ordering::Release);
                p.before_clear(EP, 0, RECEIVER_TID, false, u64::MAX, |_| {})
            });
            let second = s.spawn(|| {
                while p.phase.load(Ordering::Acquire) != WAITING {
                    core::hint::spin_loop();
                }
                let a = p.at_admission(EP, SECOND, 1, || None, 0, u64::MAX);
                assert_eq!(a, Admission::SecondReleased);
                // Released only once the claim is held.
                assert!(claimed.load(Ordering::Acquire));
                assert_eq!(p.phase.load(Ordering::Acquire), HELD);
                p.settled(EP, SECOND, Found::ReceiverNotClaimable, 4, 7);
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
        assert_eq!(p.phase.load(Ordering::Acquire), DONE);
        // One operation per boot: nothing pairs again.
        assert_eq!(
            p.at_admission(EP, FIRST, 0, || Some(RECEIVER_TID), 0, 0),
            Admission::NotInvolved
        );
    }

    /// Step-by-step setup to a held claim (first on CPU 0, second on CPU 1, paired).
    fn paired(p: &Probe) {
        contended(p);
        p.attempts.store(0, Ordering::Relaxed);
        p.endpoint.store(EP, Ordering::Relaxed);
        p.first.store(FIRST, Ordering::Relaxed);
        p.first_cpu.store(0, Ordering::Relaxed);
        p.receiver.store(RECEIVER_TID, Ordering::Relaxed);
        p.second.store(SECOND, Ordering::Relaxed);
        p.second_cpu.store(1, Ordering::Relaxed);
        p.phase.store(PAIRED, Ordering::Release);
    }

    #[test]
    fn a_timeout_fails_the_probe() {
        let p = Probe::new();
        paired(&p);
        let r = p
            .before_clear(EP, 0, RECEIVER_TID, false, 1000, |_| {})
            .unwrap();
        assert_eq!(r.failure, Some(Failure::SettleTimeout));
        assert_eq!(
            Probe::failure_of(p.phase.load(Ordering::Acquire)),
            Some(Failure::SettleTimeout)
        );
    }

    #[test]
    fn an_unrelated_settlement_fails_the_probe_and_never_releases_it_as_matched() {
        // Another caller on the same endpoint, and the paired second on another endpoint.
        for (ep, tid) in [(EP, 10014u64), (EP + 1, SECOND), (EP, FIRST)] {
            let p = Probe::new();
            paired(&p);
            let r = p
                .before_clear(EP, 0, RECEIVER_TID, false, u64::MAX, |p| {
                    p.settled(ep, tid, Found::ReceiverNotClaimable, 9, 9);
                    // The second's own settlement after it changes nothing.
                    p.settled(EP, SECOND, Found::ReceiverNotClaimable, 4, 7);
                })
                .unwrap();
            assert_eq!(r.failure, Some(Failure::Unrelated), "({ep}, {tid})");
            assert_eq!((r.unrelated_endpoint, r.unrelated_tid), (ep, tid));
            assert_eq!(r.found, None);
        }
    }

    #[test]
    fn the_negative_control_injects_an_unrelated_settlement_and_fails() {
        let p = Probe::new();
        paired(&p);
        let r = p
            .before_clear(EP, 0, RECEIVER_TID, true, u64::MAX, |_| {})
            .unwrap();
        assert_eq!(r.failure, Some(Failure::Unrelated));
        assert_eq!((r.unrelated_endpoint, r.unrelated_tid), (EP, FIRST));
        // The second is let go (the probe is over), not stranded.
        assert_eq!(
            p.at_admission(EP, SECOND, 1, || None, 0, 0),
            Admission::NotInvolved
        );
    }

    #[test]
    fn a_settlement_that_did_not_find_a_claimed_receiver_fails_the_probe() {
        let p = Probe::new();
        paired(&p);
        let r = p
            .before_clear(EP, 0, RECEIVER_TID, false, u64::MAX, |p| {
                p.settled(EP, SECOND, Found::ReceiverBlocked, 4, 7);
            })
            .unwrap();
        assert_eq!(r.failure, Some(Failure::FoundMismatch));
        assert_eq!(r.found, Some(Found::ReceiverBlocked));
    }

    #[test]
    fn settlements_outside_the_hold_are_not_observed() {
        let p = Probe::new();
        paired(&p);
        p.settled(EP, SECOND, Found::ReceiverNotClaimable, 4, 7);
        p.settled(EP, 10014, Found::ReceiverNotClaimable, 4, 7);
        assert_eq!(p.phase.load(Ordering::Acquire), PAIRED);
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
            assert!(p.before_clear(ep, cpu, waiter, false, 0, |_| {}).is_none());
        }
        assert_eq!(p.phase.load(Ordering::Acquire), PAIRED);
    }

    #[test]
    fn an_unpaired_first_holds_nothing_and_a_second_never_comes_from_its_own_cpu_or_tid() {
        let p = Probe::new();
        // An uncontended endpoint never arms.
        assert_eq!(
            p.at_admission(EP, FIRST, 0, || Some(RECEIVER_TID), 10, 0),
            Admission::NotInvolved
        );
        contended(&p);
        // A receiver that is not blocked never arms.
        assert_eq!(
            p.at_admission(EP, FIRST, 0, || None, 10, 0),
            Admission::NotInvolved
        );
        assert_eq!(
            p.at_admission(EP, FIRST, 0, || Some(RECEIVER_TID), 10, 0),
            Admission::FirstUnpaired { attempt: 1 }
        );
        assert_eq!(p.phase.load(Ordering::Acquire), IDLE);
        // While a first waits: its own CPU, its own TID or another endpoint never pairs.
        p.endpoint.store(EP, Ordering::Relaxed);
        p.first.store(FIRST, Ordering::Relaxed);
        p.first_cpu.store(0, Ordering::Relaxed);
        p.phase.store(WAITING, Ordering::Release);
        for (ep, tid, cpu) in [(EP, SECOND, 0), (EP, FIRST, 1), (EP + 1, SECOND, 1)] {
            assert_eq!(
                p.at_admission(ep, tid, cpu, || None, 0, 0),
                Admission::NotInvolved
            );
        }
        assert_eq!(p.phase.load(Ordering::Acquire), WAITING);
    }

    #[test]
    fn a_second_whose_claim_is_never_held_fails_the_probe() {
        let p = Probe::new();
        contended(&p);
        p.endpoint.store(EP, Ordering::Relaxed);
        p.first.store(FIRST, Ordering::Relaxed);
        p.first_cpu.store(0, Ordering::Relaxed);
        p.phase.store(WAITING, Ordering::Release);
        assert_eq!(
            p.at_admission(EP, SECOND, 1, || None, 0, 1000),
            Admission::SecondTimedOut
        );
        assert_eq!(p.released(0).failure, Some(Failure::ClaimNotHeld));
    }

    #[test]
    fn pairing_attempts_are_bounded() {
        let p = Probe::new();
        contended(&p);
        for n in 1..=MAX_ATTEMPTS {
            assert_eq!(
                p.at_admission(EP, FIRST, 0, || Some(RECEIVER_TID), 0, 0),
                Admission::FirstUnpaired { attempt: n }
            );
        }
        assert_eq!(
            p.at_admission(EP, FIRST, 0, || Some(RECEIVER_TID), 0, 0),
            Admission::NotInvolved
        );
    }
}
