// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! Stage 199D — the **bounded, endpoint-indexed, generation-bearing multi-pair**
//! blocked-waiter acknowledgement store.
//!
//! This replaces the Stage 199A2B3 single-outstanding-pair slot that
//! [`crate::kernel::boot::ipccall_direct_ack`] and
//! [`crate::kernel::boot::ipcreply_direct_ack`] used to be. That slot held exactly ONE
//! committed acknowledgement: a second simultaneous pair would overwrite (or steal) the
//! active unclaimed acknowledgement, so it was classified ORACLE-ONLY and defended only by
//! a fail-closed overwrite fuse. The Stage 199A2D1 race model specifies the replacement
//! implemented here.
//!
//! # Model
//!
//! The store is a fixed array of [`DIRECT_ACK_STORE_CAPACITY`] slots. Nothing is allocated
//! and nothing is unbounded: capacity exhaustion is a first-class, *refusable* outcome that
//! is reported **before** any irreversible publication occurs.
//!
//! Each slot runs a linear lifecycle:
//!
//! ```text
//!   Vacant ──reserve──▶ Reserved ──commit──▶ Committed ──consume──▶ Consumed ──release──▶ Retired
//!      ▲                   │                     │  ▲                  │
//!      └──────cancel───────┘                     │  └────restore───────┘
//!                                                └──release──▶ Released
//! ```
//!
//! `Consumed`, `Released` and `Retired` are SPENT: the next reservation for the endpoint index
//! takes the slot from any of them. IPC-LEASE1: `Retired` is the consumed acknowledgement whose
//! receive has since been retired (its waiter removed). It is terminal for restoration — the
//! receive the acknowledgement described no longer exists, so no rollback may re-arm it.
//!
//! IPC-SEAL2: a waiter removal that meets a `Reserved` slot moves it to `Interrupted` — still the
//! publisher's reservation, still invisible to consumers, but with the fact that the endpoint's
//! waiter left recorded in the word itself. Its publisher is expected to **cancel**; a commit out
//! of `Interrupted` is not refused (no transition depends on the evidence) but is counted as a
//! lease published after its waiter was removed, which the quiescent seal treats as fatal.
//!
//! * **reserve** takes exclusive ownership of a free slot for one
//!   `(endpoint_index, endpoint_generation)` pair and one waiter incarnation
//!   `{tid, asid}`. It publishes NOTHING an observer can consume — a reservation is
//!   invisible to [`DirectAckStore::consume`]. Reserve is the ONLY point at which capacity
//!   can be refused, and it refuses before the caller has performed any irreversible work.
//! * **commit** is the single irreversible publication. It consumes the
//!   [`AckReservation`] token by value (so a reservation can be committed at most once) and
//!   requires the committed fields to name exactly the endpoint and waiter incarnation the
//!   reservation was taken for.
//! * **consume** is the single ownership transfer. It is keyed by the EXACT
//!   `(endpoint_index, endpoint_generation)` pair, optionally by the exact waiter
//!   incarnation, and transitions `Committed → Consumed` with one compare-exchange, so a
//!   duplicate trap/drain cannot consume the same acknowledgement twice.
//! * **cancel** returns an uncommitted reservation to `Vacant`. Because a reservation is
//!   never observable, a cancelled pair leaves no slot occupied and no waiter identity
//!   readable — the rollback is leak-free by construction.
//! * **restore** re-arms a consumed acknowledgement for a retryable rollback of the SAME
//!   publication (matching `seq`). A publication that has been superseded cannot be
//!   restored.
//!
//! # Identity and staleness
//!
//! Every slot carries a monotonically increasing per-slot `slot_generation`, bumped on each
//! entry into `Reserved`. An [`AckReservation`] names `(slot, slot_generation)`, so a token
//! that outlived its slot (because the store was reset, or the slot was released and
//! re-reserved) can neither commit nor cancel someone else's slot.
//!
//! Consumption is rejected — and separately counted — when the endpoint index is unknown,
//! the endpoint generation differs (a stale incarnation of a recycled endpoint slot), the
//! waiter incarnation differs (a foreign or recycled task), the pair is still only
//! reserved, or the pair was already consumed. Every rejection path is fail-closed: it
//! mutates nothing and yields no acknowledgement.
//!
//! # Concurrency
//!
//! All state is per-slot atomics. Publication is a Release store of the slot state after
//! the fields; consumption is an AcqRel compare-exchange, so a consumer that wins the CAS
//! sees every field written before the commit. Slot acquisition is a `Vacant → Reserved`
//! compare-exchange, which is what makes two CPUs racing for the last free slot resolve to
//! exactly one winner and one capacity refusal.
//!
//! Reservation additionally takes a **leaf admission guard**, because the endpoint-uniqueness
//! check and the slot allocation live on different words and must be ONE decision: without it
//! two CPUs reserving the same endpoint could each observe "no live pair here" and then each
//! win a different vacant slot, leaving one endpoint index owning two slots. The guard is a
//! leaf — its critical section takes no other lock, allocates nothing, calls nothing fallible,
//! and is bounded by one pass over the fixed slot array. Commit, consume, cancel, restore and
//! every reader stay entirely lock-free.

use core::sync::atomic::{
    AtomicBool, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence,
};

/// Number of simultaneously outstanding blocked-waiter pairs one store can hold.
///
/// **Derived structurally, never chosen.** It is the length of the authoritative endpoint
/// receive-waiter table ([`crate::kernel::boot::ENDPOINT_WAITER_SLOTS`]), because a lease
/// exists exactly while an endpoint receive-waiter does: the acknowledgement is published when
/// a task commits a blocking recv-v2 and retired when that waiter is removed. There can
/// therefore never be more outstanding leases than there are waiter slots, and one slot per
/// endpoint index is not merely sufficient — it is exact.
///
/// This replaces a magic capacity of 8, which a live boot showed was smaller than the number
/// of services a normal system parks in recv-v2 at once: the store saturated, refused further
/// publication, and silently degraded those endpoints to the legacy path. The replacement is
/// deliberately NOT a larger number picked from that boot; it is tied at compile time to the
/// table that defines the bound.
///
/// The store performs no allocation: it is a fixed array sized by this constant.
pub const DIRECT_ACK_STORE_CAPACITY: usize = crate::kernel::boot::ENDPOINT_WAITER_SLOTS;

// The bound must never be smaller than the waiter table it covers. Equality is what makes the
// per-endpoint-index slot mapping total, so `reserve` cannot fail for want of a slot.
const _: () = assert!(DIRECT_ACK_STORE_CAPACITY >= crate::kernel::boot::ENDPOINT_WAITER_SLOTS);
const _: () = assert!(DIRECT_ACK_STORE_CAPACITY == crate::kernel::boot::ENDPOINT_WAITER_SLOTS);

const SLOT_VACANT: u8 = 0;
const SLOT_RESERVED: u8 = 1;
const SLOT_COMMITTED: u8 = 2;
const SLOT_CONSUMED: u8 = 3;
/// Terminal, spent, and **not** consumed: the waiter this pair was published for left through
/// a non-direct edge (legacy delivery, timeout, cancellation, death, endpoint destruction,
/// stale cleanup), so the lease is over and the acknowledgement was never handed out.
///
/// A distinct terminal state rather than a return to `Vacant`, for the same reason
/// `Consumed` is: a spent slot must stay *findable* so a duplicate release is
/// distinguishable from an absent pair, and so [`DirectAckStore::consume`] can refuse a
/// pair whose lease has already ended instead of silently delivering into a departed
/// waiter's buffers.
const SLOT_RELEASED: u8 = 4;
/// IPC-LEASE1 — terminal, spent, CONSUMED, and its receive retired.
///
/// The direct edge consumed the acknowledgement (a transaction took it) and the waiter it was
/// published for has since been removed. Before IPC-LEASE1 a release on a `Consumed` slot changed
/// nothing, so a transaction that lost its receive to a competing delivery could still re-arm the
/// acknowledgement with `restore(seq)` AFTER the competing delivery retired the waiter — the
/// acknowledgement then outlived its receive, refused the next receive's publication, and handed
/// the next direct request the old receive's destinations (IPC-SF01). The release now moves
/// `Consumed → Retired` in one compare-exchange of the whole word, and `restore` accepts only
/// `Consumed`, so the two orders resolve exactly: restore first re-arms a still-live receive and
/// the release then retires it as `Released`; release first makes the restore refuse.
///
/// Counted exactly as a release on `Consumed` always was (`releases_after_consume`), so every
/// counter keeps its meaning; only the restorability changes.
const SLOT_RETIRED: u8 = 5;
/// IPC-SEAL2 — a reservation a waiter removal has met. Exactly `Reserved` for every consumer,
/// reserver, committer and canceller; the difference is evidence, carried in the word so that
/// the mark and the reservation's resolution are ordered by the same compare-exchange.
const SLOT_INTERRUPTED: u8 = 6;

/// Reserved, whether or not a removal has met the reservation.
const fn is_reserved_state(state: u8) -> bool {
    matches!(state, SLOT_RESERVED | SLOT_INTERRUPTED)
}

/// IPC-SEAL2 — where a state stands in one reservation's life. Every transition except
/// [`DirectAckStore::restore`] strictly raises `(slot generation, rank)`, so the sum over all slots
/// is monotone while no restore runs: two equal sums mean that no slot moved in between.
const fn state_rank(state: u8) -> u64 {
    match state {
        SLOT_RESERVED => 0,
        SLOT_INTERRUPTED => 1,
        SLOT_COMMITTED => 2,
        SLOT_CONSUMED => 3,
        SLOT_RETIRED => 4,
        SLOT_RELEASED => 5,
        // Vacant: the reservation was cancelled, or the slot was never used.
        _ => 6,
    }
}
const STATE_RANKS: u64 = 8;

/// BL3c — a slot's lifecycle state and its reservation generation live in ONE word.
///
/// They used to be two atomics, and every terminal edge (`consume`, `release`, `restore`)
/// checked the endpoint generation, then the waiter, then the state, then compare-exchanged the
/// state alone. Between those steps the slot could be recycled for the SAME endpoint index's next
/// incarnation — `Consumed`/`Released` → `Reserved` → `Committed`, stamped with a new endpoint
/// generation and, as often as not, the same waiter — and the stale edge's compare-exchange out of
/// `Committed` then retired or consumed the NEW pair. One slot per endpoint index removed reuse by
/// a different endpoint, not reuse by the same one. Every entry into `Reserved` bumps the
/// generation half of this word, so a terminal edge that decides on one observed word and
/// compare-exchanges exactly that word can only ever transition the incarnation it decided on.
const STATE_BITS: u32 = 8;
const STATE_MASK: u64 = (1 << STATE_BITS) - 1;

const fn pack(slot_generation: u64, state: u8) -> u64 {
    (slot_generation << STATE_BITS) | state as u64
}

const fn word_state(word: u64) -> u8 {
    (word & STATE_MASK) as u8
}

const fn word_generation(word: u64) -> u64 {
    word >> STATE_BITS
}

/// BL3c — deterministic interleaving points for the hosted race regressions. A test arms ONE
/// closure for ONE site on its own thread; the owner runs it when it reaches that site, so the
/// interleaving under test is executed by the production owners themselves rather than hoped for
/// by spinning threads. Compiled only into the hosted test build.
#[cfg(test)]
pub(crate) mod race_hook {
    use std::boxed::Box;
    use std::cell::RefCell;

    type Armed = Option<(&'static str, Box<dyn FnOnce()>)>;

    std::thread_local! {
        static HOOK: RefCell<Armed> = const { RefCell::new(None) };
    }

    /// Run `f` the next time this thread's store operation reaches `site`.
    pub(crate) fn arm(site: &'static str, f: impl FnOnce() + 'static) {
        HOOK.with_borrow_mut(|slot| *slot = Some((site, Box::new(f))));
    }

    pub(crate) fn fire(site: &'static str) {
        let armed = HOOK.with_borrow_mut(|slot| {
            if matches!(&*slot, Some((s, _)) if *s == site) {
                slot.take().map(|(_, f)| f)
            } else {
                None
            }
        });
        if let Some(f) = armed {
            f();
        }
    }
}

/// Sentinel stored in a slot's endpoint index while the slot holds no pair.
const NO_ENDPOINT: usize = usize::MAX;

/// Exact identity of the endpoint a pair is bound to.
///
/// Both halves are load-bearing: the index selects the endpoint slot, the generation pins
/// the endpoint *incarnation*, so an acknowledgement published for a recycled endpoint slot
/// can never be consumed by a later incarnation of the same index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AckEndpoint {
    pub(crate) index: usize,
    pub(crate) generation: u64,
}

impl AckEndpoint {
    pub(crate) const fn new(index: usize, generation: u64) -> Self {
        Self { index, generation }
    }
}

/// Exact incarnation of the blocked waiter an acknowledgement belongs to (the server for a
/// blocked-server ack, the caller for a blocked-caller ack).
///
/// The address-space id is part of the identity, so a recycled thread id belonging to a
/// different address space is a DIFFERENT incarnation and cannot commit into, or consume,
/// the earlier incarnation's pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AckWaiter {
    pub(crate) tid: u64,
    pub(crate) asid: u16,
}

impl AckWaiter {
    pub(crate) const fn new(tid: u64, asid: u16) -> Self {
        Self { tid, asid }
    }
}

/// The committed acknowledgement payload: who is blocked, on which endpoint incarnation,
/// and where their userspace destinations are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AckFields {
    pub(crate) endpoint: AckEndpoint,
    pub(crate) waiter: AckWaiter,
    pub(crate) payload_user_ptr: usize,
    pub(crate) payload_user_len: usize,
    pub(crate) meta_user_ptr: usize,
    pub(crate) meta_user_len: usize,
    /// SCHED-LOCK2B — the blocked waiter's incarnation stamp, captured when its receive entered
    /// (while it was its CPU's current). Carried as payload, NOT part of [`AckWaiter`]: every
    /// match, release and absence check stays keyed on `{tid, asid}`, and the consumer validates
    /// the stamp at each placement step it takes.
    pub(crate) waiter_stamp: u64,
    /// IPC-LEASE1 — the wait generation of the ONE blocked receive this acknowledgement was
    /// published for (its endpoint waiter record's `wait_generation`, read in the same
    /// acquisition that verified the waiter). Payload like `waiter_stamp`: the store's
    /// lifecycle stays keyed on `{tid, asid}`, and the consumer binds every receiver-visible
    /// step to this exact receive — a later receive by the same waiter is a different
    /// operation and is never served with this acknowledgement's authority or destinations.
    pub(crate) receive_generation: u64,
}

/// Exclusive ownership of one reserved-but-not-yet-published slot.
///
/// Deliberately NOT `Copy`/`Clone`: [`DirectAckStore::commit`] and
/// [`DirectAckStore::cancel`] both take it by value, so a reservation resolves exactly once
/// — it cannot be committed twice, nor committed and then cancelled.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "a reservation must be committed or cancelled, or the slot leaks"]
pub(crate) struct AckReservation {
    slot: usize,
    slot_generation: u64,
    endpoint: AckEndpoint,
    waiter: AckWaiter,
    /// The wait generation of the receive this reservation is for; 0 when the reserver named
    /// none (fixtures only — both production publishers name it).
    receive_generation: u64,
}

impl AckReservation {
    /// The endpoint incarnation this reservation was taken for.
    #[allow(dead_code)]
    pub(crate) fn endpoint(&self) -> AckEndpoint {
        self.endpoint
    }

    /// The waiter incarnation this reservation was taken for.
    #[allow(dead_code)]
    pub(crate) fn waiter(&self) -> AckWaiter {
        self.waiter
    }

    /// Index of the reserved slot (diagnostics and tests only).
    #[allow(dead_code)]
    pub(crate) fn slot(&self) -> usize {
        self.slot
    }
}

/// Why [`DirectAckStore::reserve`] refused.
///
/// Both variants are refusals *before* any irreversible publication, so the caller can
/// abandon the pair without unwinding anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AckReserveError {
    /// Every slot is occupied by a live (reserved or committed) pair.
    CapacityExhausted,
    /// The endpoint incarnation already owns a live pair. Overwriting it would destroy an
    /// acknowledgement that has been published and not yet consumed — the fail-closed
    /// successor of the single-slot overwrite fuse.
    EndpointAlreadyLive,
}

/// Why [`DirectAckStore::commit`] refused. The reservation is handed back so the caller can
/// cancel it and leave no slot occupied.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AckCommitError {
    /// The committed fields name a different endpoint incarnation than the reservation.
    EndpointMismatch(AckReservation),
    /// The committed fields name a different waiter incarnation than the reservation.
    WaiterMismatch(AckReservation),
    /// The committed fields name a different receive than the reservation.
    ReceiveMismatch(AckReservation),
    /// The slot no longer belongs to this reservation (reset or released underneath it).
    Stale(AckReservation),
}

impl AckCommitError {
    /// Recover the reservation so it can be cancelled.
    pub(crate) fn into_reservation(self) -> AckReservation {
        match self {
            Self::EndpointMismatch(r)
            | Self::WaiterMismatch(r)
            | Self::ReceiveMismatch(r)
            | Self::Stale(r) => r,
        }
    }
}

/// The outcome of an attempted consumption. Every non-`Consumed` variant is fail-closed: no
/// acknowledgement is handed out and no slot state changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AckConsume {
    /// Exactly-once ownership transfer: the acknowledgement and its publication sequence.
    Consumed(AckFields, u64),
    /// No slot holds a pair for this endpoint index.
    Absent,
    /// A pair exists for this endpoint index, but for a different endpoint generation.
    StaleGeneration,
    /// The pair matches the endpoint exactly but names a different waiter incarnation.
    ForeignWaiter,
    /// The pair is reserved but not yet published.
    NotCommitted,
    /// The pair was already consumed — a duplicate trap/drain.
    AlreadyConsumed,
    /// The lease already ended through a NON-direct edge: the waiter this acknowledgement
    /// was published for has been removed (legacy delivery, timeout, cancellation, death,
    /// endpoint destruction, stale cleanup). This is the mutual-exclusion refusal — the two
    /// terminal edges can never both resolve one pair.
    AlreadyReleased,
    /// POST-U9-STABILIZATION §3A — an ENDPOINT-KEYED PROBE (no expected waiter) found this
    /// endpoint's previous lease already spent, consumed or released, and no new one published
    /// yet. **Expected and benign**: the server is between requests, which is exactly the state
    /// in which the request route takes its buffered lane. It is not a second consumption of
    /// any lease — a probe names no publication — so it is not counted as a duplicate or a
    /// crossed terminal; it has its own counter, as `release`'s `AlreadyConsumed` does.
    Spent,
}

impl AckConsume {
    /// The acknowledgement and sequence on success; `None` on every rejection.
    #[allow(dead_code)]
    pub(crate) fn ok(self) -> Option<(AckFields, u64)> {
        match self {
            Self::Consumed(fields, seq) => Some((fields, seq)),
            _ => None,
        }
    }
}

/// The outcome of an attempted **lease release** — the non-direct terminal edge, taken when
/// the endpoint receive-waiter a pair was published for is removed for any reason other than
/// a direct delivery.
///
/// Only [`AckRelease::Released`] mutates. Every other variant leaves the slot exactly as it
/// was, so a foreign, stale or repeated release is a pure no-op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AckRelease {
    /// The exact committed pair was live and its lease is now over. Carries the publication
    /// sequence that was retired. The only mutating result, and it happens at most once.
    Released(u64),
    /// No slot holds a pair for this endpoint index. **The overwhelmingly common case** —
    /// most endpoint waiters never had an acknowledgement published — and a pure no-op, so
    /// it is deliberately not counted.
    Absent,
    /// A pair exists for this endpoint index, but for a different endpoint *incarnation*.
    /// Releasing it would retire a lease belonging to a later endpoint generation.
    StaleGeneration,
    /// The pair matches the endpoint exactly but names a different waiter incarnation — a
    /// replacement task that reused the numeric TID with a fresh ASID is not our waiter.
    ForeignWaiter,
    /// The pair is reserved but not yet published: the publisher still owns it and will
    /// commit or cancel. Reachable only when a removal interleaves a publisher's
    /// reserve → commit window, which cannot happen on a uniprocessor boot.
    NotCommitted,
    /// The direct edge already consumed this pair. **Expected and benign**: it is exactly
    /// what a successful direct delivery leaves behind, since the transaction consumes the
    /// acknowledgement and then removes the waiter it delivered to.
    AlreadyConsumed,
    /// This lease was already released — a duplicate non-direct terminal.
    AlreadyReleased,
}

/// IPC-LEASE1 / IPC-SF05 / IPC-SEAL2 — what a release met, when that was not simply the live or
/// already-consumed publication of the same receive. Each such release is charged to exactly one
/// class, on the decision it actually returned, and no transition depends on the class.
///
/// A class is decided from the slot word the release observed and the identity stamped for exactly
/// that word (see [`AckSlot::identity`]) — never from a neighbouring counter or a total. The slot's
/// receive and the removed one are ordered by wait generation, which only ever grows within one
/// `{tid, asid}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReleaseAnomalyClass {
    /// A committed publication of the same waiter for an EARLIER receive. The removal still ends
    /// it — the endpoint has one waiter record, so a removal is authoritative for whatever the
    /// endpoint's slot holds for that waiter — but the publication outlived its receive. Fatal.
    CommittedOtherReceive,
    /// A consumed or retired publication of an earlier receive of the same waiter: this receive
    /// published nothing, and met the endpoint's previous, already-spent slot. Benign.
    SpentOtherReceive,
    /// A second release of the SAME receive's publication: a genuine duplicate terminal. Fatal.
    DuplicateSameReceive,
    /// A released publication of an EARLIER receive of the same waiter: this receive published
    /// nothing of its own (its publisher had not reserved yet), and its removal met the endpoint's
    /// previous, already-ended lease. Benign: nothing is owed.
    DuplicateOtherReceive,
    /// A released publication of ANOTHER waiter — the endpoint's previous receiver, whose lease
    /// ended when it left. Benign for the same reason. (A foreign lease that is still COMMITTED is
    /// refused and counted by the `foreign_waiter` fuse, never here.)
    DuplicateOtherWaiter,
    /// The slot was reserved for the very receive this removal ends: its publisher has reserved
    /// but not entered its verify → commit section. Benign only because that publisher then
    /// cancels, which the `Interrupted` mark tracks.
    ReservedSameReceive,
    /// The slot was reserved for another receive — a late publisher of one that is already over.
    /// The same obligation as [`Self::ReservedSameReceive`].
    ReservedOtherReceive,
    /// The slot was reserved, but the reservation's identity was not (or no longer) stamped: the
    /// reserver is between its compare-exchange and its stamp, or its cancel is wiping it. No
    /// identity is claimed; the obligation is tracked by the word, as above.
    ReservedUnestablished,
    /// The slot names a LATER receive of the same waiter than the one being removed. One waiter
    /// record cannot produce this order. Fatal.
    LaterReceive,
    /// A release that named no receive met a reserved slot, so whose reservation it ended is
    /// unknown. No production removal does this. Fatal.
    UnboundReserved,
    /// A release that named no receive met a released slot, so it cannot be told apart from a
    /// duplicate. No production removal does this. Fatal.
    UnboundReleased,
}

impl ReleaseAnomalyClass {
    pub(crate) const ALL: [Self; RELEASE_ANOMALY_CLASSES] = [
        Self::CommittedOtherReceive,
        Self::SpentOtherReceive,
        Self::DuplicateSameReceive,
        Self::DuplicateOtherReceive,
        Self::DuplicateOtherWaiter,
        Self::ReservedSameReceive,
        Self::ReservedOtherReceive,
        Self::ReservedUnestablished,
        Self::LaterReceive,
        Self::UnboundReserved,
        Self::UnboundReleased,
    ];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::CommittedOtherReceive => "committed_other_receive",
            Self::SpentOtherReceive => "spent_other_receive",
            Self::DuplicateSameReceive => "duplicate_same_receive",
            Self::DuplicateOtherReceive => "duplicate_other_receive",
            Self::DuplicateOtherWaiter => "duplicate_other_waiter",
            Self::ReservedSameReceive => "reserved_same_receive",
            Self::ReservedOtherReceive => "reserved_other_receive",
            Self::ReservedUnestablished => "reserved_unestablished",
            Self::LaterReceive => "later_receive",
            Self::UnboundReserved => "unbound_reserved",
            Self::UnboundReleased => "unbound_released",
        }
    }

    /// Whether one occurrence is an ownership violation whatever else happened. The complement is
    /// NOT a blanket pardon: the `Reserved*` classes also require their reservation to resolve
    /// by cancellation (see [`StoreObservation::commits_after_removal`]).
    pub(crate) const fn is_fatal(self) -> bool {
        match self {
            Self::CommittedOtherReceive
            | Self::DuplicateSameReceive
            | Self::LaterReceive
            | Self::UnboundReserved
            | Self::UnboundReleased => true,
            Self::SpentOtherReceive
            | Self::DuplicateOtherReceive
            | Self::DuplicateOtherWaiter
            | Self::ReservedSameReceive
            | Self::ReservedOtherReceive
            | Self::ReservedUnestablished => false,
        }
    }
}

/// One classified release anomaly, with both sides' identities, for a bounded diagnostic marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReleaseAnomaly {
    pub(crate) class: ReleaseAnomalyClass,
    pub(crate) slot_seq: u64,
    pub(crate) slot_waiter: AckWaiter,
    pub(crate) slot_receive_generation: u64,
    pub(crate) release_waiter: AckWaiter,
    /// 0 when the release named no receive.
    pub(crate) release_receive_generation: u64,
}

impl AckRelease {
    /// The retired publication sequence, when this call is the one that ended the lease.
    pub(crate) fn released_seq(self) -> Option<u64> {
        match self {
            Self::Released(seq) => Some(seq),
            Self::Absent
            | Self::StaleGeneration
            | Self::ForeignWaiter
            | Self::NotCommitted
            | Self::AlreadyConsumed
            | Self::AlreadyReleased => None,
        }
    }

    /// True for the outcomes that indicate a real accounting anomaly, as opposed to the
    /// ordinary no-ops (`Absent`, `AlreadyConsumed`) and the SMP-only publisher race
    /// (`NotCommitted`). These are the ones a quiescent attestation requires to be zero.
    pub(crate) fn is_anomaly(self) -> bool {
        matches!(
            self,
            Self::StaleGeneration | Self::ForeignWaiter | Self::AlreadyReleased
        )
    }
}

/// One acknowledgement slot. Every field is an independent atomic; the `state` field is the
/// publication barrier (Release on commit, AcqRel on consume).
#[derive(Debug)]
struct AckSlot {
    /// BL3c — `pack(slot_generation, state)`. The generation half is bumped on every entry into
    /// `Reserved`, so a stale [`AckReservation`] — and a stale terminal edge — is detectable.
    word: AtomicU64,
    /// IPC-SEAL2 — the slot generation whose reservation identity (`endpoint_generation`,
    /// `waiter_*`, `receive_generation`) is currently stamped. Written last by the reserver and
    /// withdrawn first by a cancel, so a reader that finds it equal to the generation of the word
    /// it observed — before and after its reads — read that reservation's identity and no other's.
    stamped_generation: AtomicU64,
    /// Store-wide monotonic publication sequence, assigned at commit.
    seq: AtomicU64,
    endpoint_generation: AtomicU64,
    waiter_tid: AtomicU64,
    waiter_asid: AtomicU16,
    payload_user_ptr: AtomicUsize,
    payload_user_len: AtomicUsize,
    meta_user_ptr: AtomicUsize,
    meta_user_len: AtomicUsize,
    waiter_stamp: AtomicU64,
    receive_generation: AtomicU64,
}

impl AckSlot {
    const fn new() -> Self {
        Self {
            word: AtomicU64::new(pack(0, SLOT_VACANT)),
            stamped_generation: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            endpoint_generation: AtomicU64::new(0),
            waiter_tid: AtomicU64::new(0),
            waiter_asid: AtomicU16::new(0),
            payload_user_ptr: AtomicUsize::new(0),
            payload_user_len: AtomicUsize::new(0),
            meta_user_ptr: AtomicUsize::new(0),
            meta_user_len: AtomicUsize::new(0),
            waiter_stamp: AtomicU64::new(0),
            receive_generation: AtomicU64::new(0),
        }
    }

    /// Wipe every identity/destination field. Called on the paths that return a slot to
    /// `Vacant`, so no waiter identity or userspace pointer survives a rollback.
    fn clear_fields(&self) {
        // Withdraw the stamp before any field changes: a reader that saw a wiped field cannot
        // then still see the stamp (the fence pairs with the one in `identity`).
        self.stamped_generation.store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        self.endpoint_generation.store(0, Ordering::Relaxed);
        self.waiter_tid.store(0, Ordering::Relaxed);
        self.waiter_asid.store(0, Ordering::Relaxed);
        self.payload_user_ptr.store(0, Ordering::Relaxed);
        self.payload_user_len.store(0, Ordering::Relaxed);
        self.meta_user_ptr.store(0, Ordering::Relaxed);
        self.meta_user_len.store(0, Ordering::Relaxed);
        self.waiter_stamp.store(0, Ordering::Relaxed);
        self.receive_generation.store(0, Ordering::Relaxed);
        self.seq.store(0, Ordering::Relaxed);
    }

    /// The endpoint incarnation this slot holds. The INDEX is the slot's own position — one
    /// slot per endpoint index — so only the generation is stored.
    fn word(&self) -> u64 {
        self.word.load(Ordering::Acquire)
    }

    fn state(&self) -> u8 {
        word_state(self.word())
    }

    /// The word is still `observed` AFTER the caller's field reads — so, outside the reserved
    /// states, those reads belong to it (see [`Self::identity`]).
    fn still(&self, observed: u64) -> bool {
        fence(Ordering::Acquire);
        self.word.load(Ordering::Relaxed) == observed
    }

    /// Return the slot to `Vacant` under a fresh generation, invalidating every outstanding token.
    fn vacate_bumped(&self) {
        let generation = word_generation(self.word.load(Ordering::Relaxed)) + 1;
        self.clear_fields();
        self.word
            .store(pack(generation, SLOT_VACANT), Ordering::Release);
    }

    fn endpoint(&self, index: usize) -> AckEndpoint {
        AckEndpoint::new(index, self.endpoint_generation.load(Ordering::Relaxed))
    }

    fn waiter(&self) -> AckWaiter {
        AckWaiter::new(
            self.waiter_tid.load(Ordering::Relaxed),
            self.waiter_asid.load(Ordering::Relaxed),
        )
    }

    fn fields(&self, index: usize) -> AckFields {
        AckFields {
            endpoint: self.endpoint(index),
            waiter: self.waiter(),
            payload_user_ptr: self.payload_user_ptr.load(Ordering::Relaxed),
            payload_user_len: self.payload_user_len.load(Ordering::Relaxed),
            meta_user_ptr: self.meta_user_ptr.load(Ordering::Relaxed),
            meta_user_len: self.meta_user_len.load(Ordering::Relaxed),
            waiter_stamp: self.waiter_stamp.load(Ordering::Relaxed),
            receive_generation: self.receive_generation.load(Ordering::Relaxed),
        }
    }

    /// The slot's word, while it is the reservation of `slot_generation` (interrupted or not).
    fn reservation_word(&self, slot_generation: u64) -> Option<u64> {
        let word = self.word();
        (word_generation(word) == slot_generation && is_reserved_state(word_state(word)))
            .then_some(word)
    }

    /// True while the slot holds a pair that is not yet consumed (reserved or committed).
    fn is_live(&self) -> bool {
        let state = self.state();
        is_reserved_state(state) || state == SLOT_COMMITTED
    }

    /// IPC-SEAL2 — the identity stamped for exactly the word `observed`.
    ///
    /// * While reserved, the owner may still be stamping (or wiping) the fields, so the stamp is
    ///   checked around the reads: a slot whose stamp is not this generation's answers `Stamping`
    ///   and none of its fields is used.
    /// * In every other occupied state the fields were written before the word was published and
    ///   are not written again until a reservation changes the word, so re-reading the word is
    ///   enough. The fence pairs with the one `reserve` issues between winning the slot and
    ///   overwriting its fields: reading any overwritten field implies seeing the new word.
    fn identity(&self, observed: u64) -> SlotIdentity {
        let state = word_state(observed);
        let generation = word_generation(observed);
        let reserved = is_reserved_state(state);
        if reserved && self.stamped_generation.load(Ordering::Acquire) != generation {
            return if self.word() == observed {
                SlotIdentity::Stamping
            } else {
                SlotIdentity::Moved
            };
        }
        let stamp = SlotStamp {
            endpoint_generation: self.endpoint_generation.load(Ordering::Relaxed),
            waiter: self.waiter(),
            receive_generation: self.receive_generation.load(Ordering::Relaxed),
            seq: self.seq.load(Ordering::Relaxed),
        };
        fence(Ordering::Acquire);
        if self.word.load(Ordering::Relaxed) != observed {
            return SlotIdentity::Moved;
        }
        if reserved && self.stamped_generation.load(Ordering::Relaxed) != generation {
            return SlotIdentity::Stamping;
        }
        SlotIdentity::Stamped(stamp)
    }
}

/// Identity fields read coherently for one observed slot word.
#[derive(Debug, Clone, Copy)]
struct SlotStamp {
    endpoint_generation: u64,
    waiter: AckWaiter,
    receive_generation: u64,
    seq: u64,
}

/// What a reader may conclude about the identity behind an observed slot word.
#[derive(Debug, Clone, Copy)]
enum SlotIdentity {
    Stamped(SlotStamp),
    /// Reserved, and the reserver has not finished stamping — or a cancel is wiping it.
    Stamping,
    /// The word changed during the read: re-decide against what the slot holds now.
    Moved,
}

/// Slot populations by state, and the two sums that make a pass over the slots comparable with
/// another pass and with the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SlotCensus {
    pub(crate) reserved: u64,
    pub(crate) interrupted: u64,
    pub(crate) committed: u64,
    pub(crate) consumed: u64,
    pub(crate) retired: u64,
    pub(crate) released: u64,
    /// Σ slot generation — one per reservation ever won (plus `unreserved_generations`).
    pub(crate) generations: u64,
    /// Σ (slot generation, state rank) — see [`state_rank`].
    pub(crate) progress: u64,
}

impl SlotCensus {
    fn add(&mut self, word: u64) {
        let state = word_state(word);
        match state {
            SLOT_RESERVED => self.reserved += 1,
            SLOT_INTERRUPTED => self.interrupted += 1,
            SLOT_COMMITTED => self.committed += 1,
            SLOT_CONSUMED => self.consumed += 1,
            SLOT_RETIRED => self.retired += 1,
            SLOT_RELEASED => self.released += 1,
            _ => {}
        }
        let generation = word_generation(word);
        self.generations = self.generations.wrapping_add(generation);
        self.progress = self
            .progress
            .wrapping_add(generation.wrapping_mul(STATE_RANKS) + state_rank(state));
    }

    /// Reservations not resolved yet.
    pub(crate) const fn in_flight(&self) -> u64 {
        self.reserved + self.interrupted
    }

    pub(crate) const fn live(&self) -> u64 {
        self.in_flight() + self.committed
    }
}

/// IPC-SEAL2 — one immutable reading of the store: every counter and every slot.
///
/// # What two equal readings prove
///
/// Let pass A finish before pass B starts, and let them be equal with `restores_begun ==
/// restores + restores_lost`. Then at the instant T between them the store held exactly the values
/// read, all at once:
///
/// * a counter only grows, so one read equal in A and B did not move in between;
/// * no restore exchange ran between A's first load and B's last one: it would have begun before
///   (then its completion, read first in A, would be missing) or during (then `restores_begun`,
///   read last in B, would differ). Every other transition raises `slots.progress`, so equal
///   sums mean that no slot moved.
///
/// # Why that is not enough, and what closes it
///
/// Equal readings say nothing about a writer paused between its exchange and its counts. Each
/// transition publishes the word FIRST and its counters afterwards (Release), so at T a paused
/// writer shows as a slot the counters have not caught up with. [`Self::unrecorded`] derives those
/// gaps so that each is ≥ 0 whatever is paused, which is why two paused writers cannot hide each
/// other. With `won` the reservations the slots' generations prove:
///
/// 1. `won − reserves` — reservations not counted;
/// 2. `won − commits − cancels − slots reserved` — resolutions not counted;
/// 3. `won + (restores_begun − restores_lost) − cancels − slots reserved − consumes − releases − slots
///    committed` — terminal edges not counted, or restores begun and not made;
/// 4. `restores_begun − restores − restores_lost` — restores in progress.
///
/// All at zero means that no transition was half recorded at T, and then `reserves = commits +
/// cancels + slots reserved` and `reserves + restores = consumes + releases + cancels + slots live`
/// follow. A negative gap, or one larger than the number of CPUs that could be mid-update, is
/// not an update in flight: it is a miscount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct StoreObservation {
    pub(crate) slots: SlotCensus,
    pub(crate) reserves: u64,
    pub(crate) commits: u64,
    pub(crate) consumes: u64,
    pub(crate) releases: u64,
    pub(crate) releases_after_consume: u64,
    pub(crate) cancels: u64,
    pub(crate) restores: u64,
    pub(crate) restores_lost: u64,
    pub(crate) restores_begun: u64,
    pub(crate) live: u64,
    pub(crate) high_watermark: u64,
    pub(crate) capacity_refusals: u64,
    pub(crate) endpoint_live_refusals: u64,
    pub(crate) stale_generation: u64,
    pub(crate) foreign_waiter: u64,
    pub(crate) duplicate_consume: u64,
    pub(crate) crossed_terminal: u64,
    pub(crate) spent_probes: u64,
    pub(crate) probes_of_reserved: u64,
    pub(crate) entitled_of_reserved: u64,
    pub(crate) interruptions: u64,
    pub(crate) cancels_after_removal: u64,
    pub(crate) commits_after_removal: u64,
    pub(crate) release_anomalies: [u64; RELEASE_ANOMALY_CLASSES],
    pub(crate) markers_suppressed: u64,
    pub(crate) unreserved_generations: u64,
}

impl StoreObservation {
    pub(crate) fn anomaly(&self, class: ReleaseAnomalyClass) -> u64 {
        self.release_anomalies[class as usize]
    }

    /// Removals that met a reservation.
    pub(crate) fn removals_of_reserved(&self) -> u64 {
        self.anomaly(ReleaseAnomalyClass::ReservedSameReceive)
            + self.anomaly(ReleaseAnomalyClass::ReservedOtherReceive)
            + self.anomaly(ReleaseAnomalyClass::ReservedUnestablished)
    }

    /// The long-standing `not_committed` total.
    pub(crate) fn not_committed(&self) -> u64 {
        self.probes_of_reserved
            + self.entitled_of_reserved
            + self.removals_of_reserved()
            + self.anomaly(ReleaseAnomalyClass::UnboundReserved)
    }

    /// The long-standing `duplicate_release` total.
    pub(crate) fn duplicate_release(&self) -> u64 {
        self.anomaly(ReleaseAnomalyClass::DuplicateSameReceive)
            + self.anomaly(ReleaseAnomalyClass::DuplicateOtherReceive)
            + self.anomaly(ReleaseAnomalyClass::DuplicateOtherWaiter)
            + self.anomaly(ReleaseAnomalyClass::UnboundReleased)
    }

    /// Classified events that are ownership violations. Every term only grows, so a nonzero value
    /// stands whatever else a reading missed.
    pub(crate) fn fatal_events(&self) -> u64 {
        ReleaseAnomalyClass::ALL
            .iter()
            .filter(|class| class.is_fatal())
            .fold(
                self.entitled_of_reserved
                    .saturating_add(self.commits_after_removal),
                |sum, class| sum.saturating_add(self.anomaly(*class)),
            )
    }

    /// Classified events that are safe by the transitions they describe.
    pub(crate) fn benign_events(&self) -> u64 {
        ReleaseAnomalyClass::ALL
            .iter()
            .filter(|class| !class.is_fatal())
            .fold(self.probes_of_reserved, |sum, class| {
                sum.saturating_add(self.anomaly(*class))
            })
    }

    /// The gaps between the slots and the counters, in the order the type's documentation derives
    /// them, then the occupancy gauge.
    pub(crate) fn unrecorded(&self) -> [i64; 5] {
        // Wrapping throughout: a corrupt count must read as a gap, not trap in the seal.
        let gap = |more: u64, less: &[u64]| {
            less.iter().fold(more, |left, n| left.wrapping_sub(*n)) as i64
        };
        // Reservations actually won, by the slots. Both gaps start from it rather than the second from
        // `reserves`, or a reservation not counted yet would offset a commit not counted yet.
        let won = self
            .slots
            .generations
            .wrapping_sub(self.unreserved_generations);
        [
            gap(won, &[self.reserves]),
            gap(won, &[self.commits, self.cancels, self.slots.in_flight()]),
            gap(
                won.wrapping_add(self.restores_begun),
                &[
                    self.restores_lost,
                    self.cancels,
                    self.slots.in_flight(),
                    self.consumes,
                    self.releases,
                    self.slots.committed,
                ],
            ),
            gap(self.restores_begun, &[self.restores, self.restores_lost]),
            // Moves in both directions (its update follows the transition's own counter), so its
            // magnitude is what counts.
            gap(self.live, &[self.slots.live()]).abs(),
        ]
    }
}

/// The bounded, endpoint-indexed, generation-bearing multi-pair acknowledgement store.
#[derive(Debug)]
pub(crate) struct DirectAckStore {
    slots: [AckSlot; DIRECT_ACK_STORE_CAPACITY],
    /// Leaf admission guard, held ONLY across the reservation's slot-allocation and
    /// endpoint-uniqueness decision.
    ///
    /// It exists because those two steps must be ONE atomic decision: without it, two CPUs
    /// reserving the same endpoint can each observe "no live pair here" and then each win a
    /// different vacant slot, leaving one endpoint index owning two slots. No CAS ordering
    /// fixes that on its own — the check and the allocation are on different words.
    ///
    /// It is a leaf: the critical section takes no other lock, allocates nothing, calls
    /// nothing fallible, and is bounded by one pass over the fixed slot array. Every other
    /// operation — commit, consume, cancel, restore, snapshot — stays entirely lock-free.
    admission: AtomicBool,
    next_seq: AtomicU64,
    /// Simultaneous LIVE-pair occupancy, maintained incrementally on every state transition
    /// into and out of `Reserved`/`Committed`. Incremental rather than scanned because the
    /// table is now one slot per endpoint index and reservation runs on every blocking
    /// recv-v2 commit; [`DirectAckStore::live_pair_count_scan`] proves it agrees with the
    /// slots themselves.
    live: AtomicUsize,
    reserves: AtomicU64,
    /// Highest simultaneous LIVE-pair occupancy observed this boot. Never exceeds
    /// [`DIRECT_ACK_STORE_CAPACITY`] by construction: it is sampled under the admission
    /// guard immediately after a reservation is stamped.
    occupancy_high_watermark: AtomicUsize,
    capacity_refusals: AtomicU64,
    endpoint_live_refusals: AtomicU64,
    stale_generation_rejections: AtomicU64,
    foreign_waiter_rejections: AtomicU64,
    /// IPC-SEAL2 — endpoint-keyed probes that met a publication still in flight. The probe names
    /// no lease and takes nothing: its caller uses the buffered lane, and the publisher resolves its
    /// own reservation. Reported, never fatal.
    probes_of_reserved: AtomicU64,
    /// IPC-SEAL2 — an ENTITLED consumer (it named the waiter) met a reservation: it was promised a
    /// publication that does not exist. Fatal. No production consumer is entitled today.
    entitled_of_reserved: AtomicU64,
    /// IPC-SEAL2 — reservations moved to `Interrupted` by a removal, once per reservation.
    interruptions: AtomicU64,
    /// IPC-SEAL2 — interrupted reservations their publisher then cancelled, as it must.
    cancels_after_removal: AtomicU64,
    /// IPC-SEAL2 — interrupted reservations that were published anyway. Fatal.
    commits_after_removal: AtomicU64,
    duplicate_consume_rejections: AtomicU64,
    /// Consumption refused because the lease had already ended through a non-direct edge.
    /// The mutual-exclusion counter: it is the direct edge arriving after the waiter left.
    crossed_terminal_rejections: AtomicU64,
    /// Endpoint-keyed probes that found a spent lease — see [`AckConsume::Spent`]. Not a fuse.
    spent_probes: AtomicU64,
    commits: AtomicU64,
    consumes: AtomicU64,
    /// Leases retired through the non-direct terminal edge. The fourth resolution alongside
    /// consume and cancel: `reserves + restores == consumes + releases + cancels` once no lease
    /// is live.
    releases: AtomicU64,
    /// Releases that found the pair already consumed by the direct edge. Not an anomaly —
    /// one is produced by every successful direct delivery — but tracked, because it is the
    /// bridge term that makes the reserve/terminal balance legible.
    releases_after_consume: AtomicU64,
    cancels: AtomicU64,
    /// IPC-ACCOUNT1 / IPC-SF02 — successful `Consumed → Committed` exchanges. A re-armed lease
    /// reaches a second terminal edge without a second reservation, so this is the credit that
    /// second edge is charged against. Neither a reservation nor an initial commit; a refused
    /// restore (stale sequence, retired receive, lost exchange) earns nothing.
    restores: AtomicU64,
    /// IPC-SEAL2 — restore exchanges begun, and those that lost. `begun == restores + lost` exactly
    /// when no restore is in flight; restore is the one transition that lowers a slot's rank, so
    /// an observation needs to know that none ran. Rollback path only.
    restores_begun: AtomicU64,
    restores_lost: AtomicU64,
    /// IPC-SEAL2 — slot generations that no reservation accounts for: [`Self::reset`] and the
    /// fixture-only [`Self::release_endpoint_index`] also bump a slot. 0 on every real boot.
    unreserved_generations: AtomicU64,
    /// IPC-LEASE1 / IPC-SF05 — receive-bound release anomalies, one counter per
    /// [`ReleaseAnomalyClass`] (in declaration order). Observational only.
    release_anomalies: [AtomicU64; RELEASE_ANOMALY_CLASSES],
    /// IPC-LEASE1 — how many release-anomaly markers this store may still print this boot.
    /// The counters keep counting past it; the markers only name a few concrete instances.
    anomaly_markers_left: AtomicU32,
    /// IPC-SEAL2 — a separate budget for the fatal classes, so ordinary ones cannot spend it.
    fatal_markers_left: AtomicU32,
    /// IPC-SEAL2 — classified releases whose marker was not printed because a budget was spent.
    anomaly_markers_suppressed: AtomicU64,
}

/// Number of [`ReleaseAnomalyClass`] variants.
pub(crate) const RELEASE_ANOMALY_CLASSES: usize = 11;

/// IPC-LEASE1 — release-anomaly markers each store may print per boot, for the fatal classes and
/// for the others separately (IPC-SEAL2).
pub(crate) const RELEASE_ANOMALY_MARKERS: u32 = 8;

impl DirectAckStore {
    pub(crate) const fn new() -> Self {
        Self {
            slots: [const { AckSlot::new() }; DIRECT_ACK_STORE_CAPACITY],
            admission: AtomicBool::new(false),
            next_seq: AtomicU64::new(1),
            live: AtomicUsize::new(0),
            reserves: AtomicU64::new(0),
            occupancy_high_watermark: AtomicUsize::new(0),
            capacity_refusals: AtomicU64::new(0),
            endpoint_live_refusals: AtomicU64::new(0),
            stale_generation_rejections: AtomicU64::new(0),
            foreign_waiter_rejections: AtomicU64::new(0),
            probes_of_reserved: AtomicU64::new(0),
            entitled_of_reserved: AtomicU64::new(0),
            interruptions: AtomicU64::new(0),
            cancels_after_removal: AtomicU64::new(0),
            commits_after_removal: AtomicU64::new(0),
            duplicate_consume_rejections: AtomicU64::new(0),
            crossed_terminal_rejections: AtomicU64::new(0),
            spent_probes: AtomicU64::new(0),
            commits: AtomicU64::new(0),
            consumes: AtomicU64::new(0),
            releases: AtomicU64::new(0),
            releases_after_consume: AtomicU64::new(0),
            cancels: AtomicU64::new(0),
            restores: AtomicU64::new(0),
            restores_begun: AtomicU64::new(0),
            restores_lost: AtomicU64::new(0),
            unreserved_generations: AtomicU64::new(0),
            release_anomalies: [const { AtomicU64::new(0) }; RELEASE_ANOMALY_CLASSES],
            anomaly_markers_left: AtomicU32::new(RELEASE_ANOMALY_MARKERS),
            fatal_markers_left: AtomicU32::new(RELEASE_ANOMALY_MARKERS),
            anomaly_markers_suppressed: AtomicU64::new(0),
        }
    }

    /// Return every slot to `Vacant`, wipe all identities, and zero every counter.
    ///
    /// Test setup / between-boot reset only. Bumping each slot generation invalidates any
    /// outstanding [`AckReservation`], so a token that survives a reset can neither commit
    /// nor cancel into the fresh store.
    pub(crate) fn reset(&self) {
        let mut generations = 0u64;
        for slot in &self.slots {
            slot.vacate_bumped();
            generations = generations.wrapping_add(word_generation(slot.word()));
        }
        self.unreserved_generations
            .store(generations, Ordering::Relaxed);
        self.live.store(0, Ordering::Relaxed);
        self.reserves.store(0, Ordering::Relaxed);
        self.occupancy_high_watermark.store(0, Ordering::Relaxed);
        self.capacity_refusals.store(0, Ordering::Relaxed);
        self.endpoint_live_refusals.store(0, Ordering::Relaxed);
        self.stale_generation_rejections.store(0, Ordering::Relaxed);
        self.foreign_waiter_rejections.store(0, Ordering::Relaxed);
        self.probes_of_reserved.store(0, Ordering::Relaxed);
        self.entitled_of_reserved.store(0, Ordering::Relaxed);
        self.interruptions.store(0, Ordering::Relaxed);
        self.cancels_after_removal.store(0, Ordering::Relaxed);
        self.commits_after_removal.store(0, Ordering::Relaxed);
        self.duplicate_consume_rejections
            .store(0, Ordering::Relaxed);
        self.crossed_terminal_rejections.store(0, Ordering::Relaxed);
        self.spent_probes.store(0, Ordering::Relaxed);
        self.commits.store(0, Ordering::Relaxed);
        self.consumes.store(0, Ordering::Relaxed);
        self.releases.store(0, Ordering::Relaxed);
        self.releases_after_consume.store(0, Ordering::Relaxed);
        self.cancels.store(0, Ordering::Relaxed);
        self.restores.store(0, Ordering::Relaxed);
        self.restores_begun.store(0, Ordering::Relaxed);
        self.restores_lost.store(0, Ordering::Relaxed);
        for counter in &self.release_anomalies {
            counter.store(0, Ordering::Relaxed);
        }
        self.anomaly_markers_left
            .store(RELEASE_ANOMALY_MARKERS, Ordering::Relaxed);
        self.fatal_markers_left
            .store(RELEASE_ANOMALY_MARKERS, Ordering::Relaxed);
        self.anomaly_markers_suppressed.store(0, Ordering::Relaxed);
    }

    fn next_seq(&self) -> u64 {
        self.next_seq.fetch_add(1, Ordering::Relaxed)
    }

    /// The slot that serves this endpoint index, or `None` when the index is outside the
    /// endpoint table.
    ///
    /// **One slot per endpoint index**: the slot's position IS the endpoint index. This is
    /// what makes several previously-hard properties structural rather than enforced:
    ///
    /// * endpoint uniqueness is impossible to violate — an index cannot occupy two slots, so
    ///   the reservation no longer needs a lock to make "check uniqueness" and "allocate a
    ///   slot" one decision; it is a single compare-exchange on one word;
    /// * capacity exhaustion cannot happen — every endpoint index always has its slot, so a
    ///   reservation can only be refused because a LIVE pair already holds it;
    /// * no slot is ever recycled between endpoints, so a release can never retire a pair
    ///   belonging to some other endpoint that took over the slot meanwhile.
    ///
    /// A spent slot (`Consumed`/`Released`) keeps its endpoint generation and sequence, which
    /// is what preserves duplicate detection and lets [`Self::restore`] re-arm a rollback of
    /// the same publication.
    fn slot_for(&self, endpoint_index: usize) -> Option<&AckSlot> {
        self.slots.get(endpoint_index)
    }

    /// Reserve the slot for `(endpoint, waiter)`.
    ///
    /// This is the ONLY refusal point, and it happens before any irreversible publication: on
    /// `Err` the caller has published nothing and has nothing to unwind. A successful
    /// reservation is invisible to consumers until [`Self::commit`].
    ///
    /// With one slot per endpoint index the whole decision is a single compare-exchange on
    /// that slot's state word — no lock, and no allocation policy to get wrong. The slot may
    /// be taken from `Vacant` (never used) or from any SPENT terminal state,
    /// `Consumed`/`Released`/`Retired` (this endpoint's previous lease, already resolved). It may not be
    /// taken from `Reserved` or `Committed`: that is a LIVE pair, and preserving it untouched
    /// is the fail-closed overwrite fuse.
    ///
    /// Names no receive: fixtures and store-level tests only. Production uses
    /// [`Self::reserve_receive`].
    pub(crate) fn reserve(
        &self,
        endpoint: AckEndpoint,
        waiter: AckWaiter,
    ) -> Result<AckReservation, AckReserveError> {
        self.reserve_receive(endpoint, waiter, 0)
    }

    /// [`Self::reserve`], naming the one blocked receive (its wait generation) the reservation is
    /// for, so a removal that meets it can say whose reservation it met (IPC-SEAL2).
    pub(crate) fn reserve_receive(
        &self,
        endpoint: AckEndpoint,
        waiter: AckWaiter,
        receive_generation: u64,
    ) -> Result<AckReservation, AckReserveError> {
        // An endpoint index outside the table has no slot. It cannot arise — the endpoint and
        // waiter tables are the same length — so this is a fail-closed guard, not a capacity
        // bound; the store can no longer run out of room for a valid index.
        let Some(slot) = self.slot_for(endpoint.index) else {
            self.capacity_refusals.fetch_add(1, Ordering::Release);
            return Err(AckReserveError::CapacityExhausted);
        };
        let slot_generation = loop {
            let current = slot.word();
            let state = word_state(current);
            if is_reserved_state(state) || state == SLOT_COMMITTED {
                self.endpoint_live_refusals.fetch_add(1, Ordering::Release);
                return Err(AckReserveError::EndpointAlreadyLive);
            }
            // BL3c: entering `Reserved` bumps the generation in the same compare-exchange, so
            // every word a terminal edge observed before this point is now unmatchable.
            let next = word_generation(current) + 1;
            if slot
                .word
                .compare_exchange(
                    current,
                    pack(next, SLOT_RESERVED),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                break next;
            }
            // Lost the race for this endpoint's slot; re-read and re-decide.
        };
        #[cfg(test)]
        race_hook::fire("reserve_transitioned");
        // IPC-SEAL2: whoever reads one of the overwritten fields below also sees the new word (see
        // `AckSlot::identity`). A compare-exchange alone does not order its own store before the
        // later ones on AArch64. A compiler fence on x86_64.
        fence(Ordering::Release);
        // Won the slot: stamp the identity the reservation is bound to. The pair is still
        // invisible to `consume` (state is Reserved, not Committed).
        slot.seq.store(0, Ordering::Relaxed);
        slot.endpoint_generation
            .store(endpoint.generation, Ordering::Relaxed);
        slot.waiter_tid.store(waiter.tid, Ordering::Relaxed);
        slot.waiter_asid.store(waiter.asid, Ordering::Relaxed);
        slot.payload_user_ptr.store(0, Ordering::Relaxed);
        slot.payload_user_len.store(0, Ordering::Relaxed);
        slot.meta_user_ptr.store(0, Ordering::Relaxed);
        slot.meta_user_len.store(0, Ordering::Relaxed);
        slot.waiter_stamp.store(0, Ordering::Relaxed);
        slot.receive_generation
            .store(receive_generation, Ordering::Relaxed);
        slot.stamped_generation
            .store(slot_generation, Ordering::Release);
        // IPC-SEAL2: every lifecycle counter is incremented with Release ordering, after the
        // exchange it counts, so an observer that sees the count sees the transition. The
        // observation's equations rely on that order (see `StoreObservation`).
        self.reserves.fetch_add(1, Ordering::Release);
        // Occupancy is maintained incrementally rather than scanned: with one slot per
        // endpoint index a scan is O(table), and this runs on every blocking recv-v2 commit.
        // `live_pair_count_scan` proves the counter agrees with the slots.
        let live = self.live.fetch_add(1, Ordering::Release) + 1;
        self.occupancy_high_watermark
            .fetch_max(live, Ordering::Relaxed);
        // IPC-LEASE1: the reservation is stamped and in flight; its publisher has not decided yet.
        #[cfg(test)]
        race_hook::fire("reserve_won");
        Ok(AckReservation {
            slot: endpoint.index,
            slot_generation,
            endpoint,
            waiter,
            receive_generation,
        })
    }

    /// True iff the reservation still owns its slot.
    fn reservation_owns(&self, reservation: &AckReservation) -> bool {
        self.slots[reservation.slot]
            .reservation_word(reservation.slot_generation)
            .is_some()
    }

    /// Resolve the reservation of `slot_generation` to `state` in one compare-exchange of the word.
    /// Returns whether a removal had interrupted it, or `None` if the slot no longer belongs to
    /// it. The only competing writer is a removal's `Reserved → Interrupted` mark, which happens
    /// at most once per reservation, so this loop runs at most twice.
    fn resolve_reservation(slot: &AckSlot, slot_generation: u64, state: u8) -> Option<bool> {
        loop {
            let observed = slot.reservation_word(slot_generation)?;
            if slot
                .word
                .compare_exchange(
                    observed,
                    pack(slot_generation, state),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                return Some(word_state(observed) == SLOT_INTERRUPTED);
            }
        }
    }

    /// Publish the acknowledgement — the single irreversible step.
    ///
    /// Consumes the reservation, so one reservation commits at most once. The fields must
    /// name exactly the endpoint incarnation and waiter incarnation the reservation was
    /// taken for; anything else is refused and the reservation is handed back for
    /// cancellation. Returns the publication sequence.
    pub(crate) fn commit(
        &self,
        reservation: AckReservation,
        fields: AckFields,
    ) -> Result<u64, AckCommitError> {
        if fields.endpoint != reservation.endpoint {
            return Err(AckCommitError::EndpointMismatch(reservation));
        }
        if fields.waiter != reservation.waiter {
            return Err(AckCommitError::WaiterMismatch(reservation));
        }
        if reservation.receive_generation != 0
            && fields.receive_generation != reservation.receive_generation
        {
            return Err(AckCommitError::ReceiveMismatch(reservation));
        }
        if !self.reservation_owns(&reservation) {
            return Err(AckCommitError::Stale(reservation));
        }
        // IPC-LEASE1: the instant before the publication becomes visible.
        #[cfg(test)]
        race_hook::fire("commit_entered");
        let slot = &self.slots[reservation.slot];
        let seq = self.next_seq();
        slot.payload_user_ptr
            .store(fields.payload_user_ptr, Ordering::Relaxed);
        slot.payload_user_len
            .store(fields.payload_user_len, Ordering::Relaxed);
        slot.meta_user_ptr
            .store(fields.meta_user_ptr, Ordering::Relaxed);
        slot.meta_user_len
            .store(fields.meta_user_len, Ordering::Relaxed);
        slot.waiter_stamp
            .store(fields.waiter_stamp, Ordering::Relaxed);
        slot.receive_generation
            .store(fields.receive_generation, Ordering::Relaxed);
        slot.seq.store(seq, Ordering::Relaxed);
        // Release: every field above is visible to any consumer that acquires this state. Only
        // the reservation's owner moves the word out of exactly this `Reserved` value.
        let Some(interrupted) =
            Self::resolve_reservation(slot, reservation.slot_generation, SLOT_COMMITTED)
        else {
            return Err(AckCommitError::Stale(reservation));
        };
        #[cfg(test)]
        race_hook::fire("commit_transitioned");
        if interrupted {
            // IPC-SEAL2: a removal ended the endpoint's waiter while this publication was in
            // flight, and it was published all the same. Counted BEFORE `commits`, so an observer
            // that sees the reservation resolved also sees how.
            self.commits_after_removal.fetch_add(1, Ordering::Release);
        }
        self.commits.fetch_add(1, Ordering::Release);
        Ok(seq)
    }

    /// Abandon an uncommitted reservation.
    ///
    /// Returns the slot to `Vacant` with every identity and destination wiped. Because a
    /// reservation was never observable, this leaves no slot occupied and no waiter
    /// identity readable — the rollback is leak-free. Returns `false` for a stale token
    /// (the slot already moved on), which changes nothing.
    pub(crate) fn cancel(&self, reservation: AckReservation) -> bool {
        if !self.reservation_owns(&reservation) {
            return false;
        }
        let slot = &self.slots[reservation.slot];
        slot.clear_fields();
        #[cfg(test)]
        race_hook::fire("cancel_wiped");
        let Some(interrupted) =
            Self::resolve_reservation(slot, reservation.slot_generation, SLOT_VACANT)
        else {
            return false;
        };
        #[cfg(test)]
        race_hook::fire("cancel_transitioned");
        if interrupted {
            self.cancels_after_removal.fetch_add(1, Ordering::Release);
        }
        self.cancels.fetch_add(1, Ordering::Release);
        self.live.fetch_sub(1, Ordering::Release);
        true
    }

    /// Consume the acknowledgement published for EXACTLY this endpoint incarnation, at most
    /// once.
    ///
    /// When `expect_waiter` is `Some`, the stored waiter incarnation must match exactly;
    /// this is the caller/server incarnation check for consumers that already know whose
    /// acknowledgement they are entitled to. Every rejection is classified and counted, and
    /// mutates no slot state.
    pub(crate) fn consume(
        &self,
        endpoint: AckEndpoint,
        expect_waiter: Option<AckWaiter>,
    ) -> AckConsume {
        let Some(slot) = self.slot_for(endpoint.index) else {
            return AckConsume::Absent;
        };
        // BL3c: every decision below is made against ONE observed word, and the transition is
        // a compare-exchange of exactly that word. If the slot moved in between — consumed,
        // released, or recycled for this index's next incarnation — the exchange fails and the
        // decision is re-made against what the slot holds now; a stale consumer can therefore
        // never consume a later incarnation's pair.
        loop {
            let observed = slot.word();
            #[cfg(test)]
            race_hook::fire("consume_observed");
            let state = word_state(observed);
            if state == SLOT_VACANT {
                return AckConsume::Absent;
            }
            // IPC-SEAL2: a reservation's fields are still being stamped (or wiped) by its owner, so
            // they are read only through the validated accessor. An unstamped one names no
            // endpoint incarnation, waiter or receive: nothing is compared against it.
            if is_reserved_state(state) {
                match slot.identity(observed) {
                    SlotIdentity::Moved => continue,
                    SlotIdentity::Stamped(stamp)
                        if stamp.endpoint_generation != endpoint.generation =>
                    {
                        self.stale_generation_rejections
                            .fetch_add(1, Ordering::Release);
                        return AckConsume::StaleGeneration;
                    }
                    SlotIdentity::Stamped(stamp)
                        if expect_waiter.is_some_and(|expected| expected != stamp.waiter) =>
                    {
                        self.foreign_waiter_rejections
                            .fetch_add(1, Ordering::Release);
                        return AckConsume::ForeignWaiter;
                    }
                    SlotIdentity::Stamped(_) | SlotIdentity::Stamping => {}
                }
                // IPC-SF04: a probe that lands in a publisher's reserve → commit window is not a
                // consumer of that publication; an entitled consumer is.
                let counter = if expect_waiter.is_none() {
                    &self.probes_of_reserved
                } else {
                    &self.entitled_of_reserved
                };
                counter.fetch_add(1, Ordering::Release);
                return AckConsume::NotCommitted;
            }
            if slot.endpoint_generation.load(Ordering::Relaxed) != endpoint.generation {
                // IPC-SEAL2: a rejection performs no exchange, so nothing else would notice that
                // the generation was read from the slot's NEXT reservation.
                if !slot.still(observed) {
                    continue;
                }
                self.stale_generation_rejections
                    .fetch_add(1, Ordering::Release);
                return AckConsume::StaleGeneration;
            }
            // POST-U9-STABILIZATION §3A — A PROBE IS NOT A CONSUMER OF ANY PARTICULAR LEASE.
            //
            // Both production consumers are endpoint-keyed probes: "is there a live
            // acknowledgement for this endpoint incarnation right now?". A slot in a SPENT state
            // answers "no" — the endpoint's previous lease ended and its server has not
            // re-published — and that is the ordinary between-requests state in which the request
            // route takes its buffered lane. It used to be counted as `duplicate_consume` (or
            // `crossed_terminal` for a released slot), fuses that name a second resolution of ONE
            // lease, so a boot whose client merely called while the server was busy failed its
            // quiescent seal intermittently.
            //
            // What stays a fuse is unchanged: an ENTITLED consumer (`expect_waiter` is `Some`)
            // finding its lease spent, and a duplicate resolution of a committed pair below.
            if expect_waiter.is_none()
                && (state == SLOT_CONSUMED || state == SLOT_RELEASED || state == SLOT_RETIRED)
            {
                self.spent_probes.fetch_add(1, Ordering::Relaxed);
                return AckConsume::Spent;
            }
            // MUTUAL EXCLUSION, checked before the waiter compare: a released slot no longer
            // names a waiter that is entitled to anything, so comparing identities first would
            // misreport an ended lease as a foreign waiter. The two terminal edges can never
            // both resolve one pair.
            if state == SLOT_RELEASED {
                self.crossed_terminal_rejections
                    .fetch_add(1, Ordering::Release);
                return AckConsume::AlreadyReleased;
            }
            if let Some(expected) = expect_waiter
                && slot.waiter() != expected
            {
                if !slot.still(observed) {
                    continue;
                }
                self.foreign_waiter_rejections
                    .fetch_add(1, Ordering::Release);
                return AckConsume::ForeignWaiter;
            }
            match state {
                // IPC-LEASE1: a `Retired` slot was consumed exactly like a `Consumed` one; a
                // second entitled consumer of it is the same duplicate.
                SLOT_CONSUMED | SLOT_RETIRED => {
                    self.duplicate_consume_rejections
                        .fetch_add(1, Ordering::Release);
                    return AckConsume::AlreadyConsumed;
                }
                SLOT_COMMITTED => {}
                // `SLOT_RELEASED` is already refused above; `SLOT_VACANT` cannot be found.
                _ => return AckConsume::Absent,
            }
            // The fields are read BEFORE the exchange: once it succeeds the slot is spent and may
            // be re-reserved for the next incarnation at once, which overwrites them. Reading
            // them first is safe because a re-reservation would have changed the word.
            let fields = slot.fields(endpoint.index);
            let seq = slot.seq.load(Ordering::Relaxed);
            // Exactly-once ownership transfer, of exactly the incarnation observed.
            if slot
                .word
                .compare_exchange(
                    observed,
                    pack(word_generation(observed), SLOT_CONSUMED),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                #[cfg(test)]
                race_hook::fire("consume_transitioned");
                self.consumes.fetch_add(1, Ordering::Release);
                self.live.fetch_sub(1, Ordering::Release);
                return AckConsume::Consumed(fields, seq);
            }
            // The word moved under us: re-decide against what the slot holds now.
        }
    }

    /// End the lease on the acknowledgement published for EXACTLY this endpoint incarnation
    /// and waiter incarnation — the **non-direct terminal edge**, at most once.
    ///
    /// This is what makes the lease owned by the endpoint waiter's lifecycle rather than by
    /// the direct delivery path. A pair is published when a task commits a blocking recv-v2;
    /// before this edge existed the only way to retire one was a direct delivery's
    /// [`Self::consume`], so every waiter satisfied by the legacy path, a timeout, a
    /// cancellation, task or server death, endpoint destruction, or stale cleanup orphaned a
    /// committed slot **permanently**. Publication was driven by blocking and consumption by
    /// delivery, and the two were never paired.
    ///
    /// Identity is exact in all four components: endpoint index, endpoint generation, waiter
    /// TID and waiter ASID. A stale generation or a foreign waiter mutates nothing, so a
    /// replacement task that reused a numeric TID can never retire its predecessor's lease,
    /// and a recycled endpoint slot can never retire the previous incarnation's.
    /// # No lock, by construction
    ///
    /// Release used to need the leaf admission guard, because a release that observed a slot
    /// as `Committed` could otherwise retire a *different* pair that had been consumed,
    /// re-reserved and re-committed into that slot meanwhile. One slot per endpoint index stops a
    /// DIFFERENT endpoint from taking the slot over, but not the SAME index's next incarnation
    /// (BL3c): that recycling is what a compare-exchange of the state alone could not see. The
    /// exchange is therefore of the whole slot word — state and reservation generation together —
    /// exactly as observed, so the retirement is exactly-once and of exactly the incarnation the
    /// release decided on, and every operation on the store stays lock-free.
    pub(crate) fn release(&self, endpoint: AckEndpoint, waiter: AckWaiter) -> AckRelease {
        self.release_counted(endpoint, waiter, None, None).0
    }

    /// IPC-LEASE1 — the waiter removal performed BY the transaction that holds this endpoint's
    /// consumed acknowledgement (`held_seq`), as part of claiming the exact waiter it is
    /// delivering to.
    ///
    /// That removal does not end the receive: the transaction owns the receive and will either
    /// deliver it, give it up, or put the waiter back for a retry. So when the slot is exactly
    /// the transaction's own `Consumed` publication, the retirement is DEFERRED to the claim's
    /// settlement ([`Self::retire_consumed`] on consume/cancel; nothing on restore, which
    /// re-publishes the same receive and leaves the acknowledgement restorable by its owner).
    /// The removal is still counted exactly as before (`releases_after_consume`), so no counter
    /// changes meaning. Any other slot state is an ordinary [`Self::release`].
    pub(crate) fn release_holding(
        &self,
        endpoint: AckEndpoint,
        waiter: AckWaiter,
        held_seq: u64,
    ) -> AckRelease {
        self.release_counted(endpoint, waiter, Some(held_seq), None)
            .0
    }

    /// IPC-LEASE1 — the release performed by a waiter REMOVAL, which knows the exact receive it
    /// ends (`receive_generation`, the removed record's wait generation) and, for a direct
    /// transaction's own claim, the publication it holds (`held_seq`, see
    /// [`Self::release_holding`]).
    ///
    /// Every transition is exactly [`Self::release`]'s / [`Self::release_holding`]'s: the
    /// endpoint has one waiter record, so its removal is authoritative for whatever this
    /// waiter's slot holds. What the receive generation adds is the evidence — when the slot
    /// is not simply this receive's own live publication, the shape is classified and counted
    /// ([`ReleaseAnomaly`]) for the caller to report.
    pub(crate) fn release_receive(
        &self,
        endpoint: AckEndpoint,
        waiter: AckWaiter,
        receive_generation: u64,
        held_seq: Option<u64>,
    ) -> (AckRelease, Option<ReleaseAnomaly>) {
        self.release_counted(endpoint, waiter, held_seq, Some(receive_generation))
    }

    /// Every release: decide, then charge its class once, on the final decision — the
    /// classification inside the loop may be redone when an exchange loses and the slot is re-read.
    fn release_counted(
        &self,
        endpoint: AckEndpoint,
        waiter: AckWaiter,
        held_seq: Option<u64>,
        receive_generation: Option<u64>,
    ) -> (AckRelease, Option<ReleaseAnomaly>) {
        let (result, anomaly) = self.release_inner(endpoint, waiter, held_seq, receive_generation);
        if let Some(anomaly) = anomaly {
            self.release_anomalies[anomaly.class as usize].fetch_add(1, Ordering::Release);
        }
        (result, anomaly)
    }

    /// Take one marker for `class` from this boot's budgets; `false` once its budget is spent, and
    /// that refusal is counted — a missing marker is never mistaken for a missing event.
    pub(crate) fn take_anomaly_marker(&self, class: ReleaseAnomalyClass) -> bool {
        let budget = if class.is_fatal() {
            &self.fatal_markers_left
        } else {
            &self.anomaly_markers_left
        };
        let taken = budget
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if !taken {
            self.anomaly_markers_suppressed
                .fetch_add(1, Ordering::Release);
        }
        taken
    }

    /// Receive-bound release anomalies of `class` this boot.
    pub(crate) fn release_anomaly_count(&self, class: ReleaseAnomalyClass) -> u64 {
        self.release_anomalies[class as usize].load(Ordering::Acquire)
    }

    /// Classify without counting — see [`Self::release_receive`]. `None` for the ordinary
    /// outcomes. Pure: `state` and `identity` both belong to the one word the release decided on.
    fn classify_release(
        state: u8,
        identity: SlotIdentity,
        waiter: AckWaiter,
        receive_generation: Option<u64>,
    ) -> Option<ReleaseAnomaly> {
        let reserved = is_reserved_state(state);
        let stamp = match identity {
            SlotIdentity::Stamped(stamp) => Some(stamp),
            SlotIdentity::Stamping | SlotIdentity::Moved => None,
        };
        // A reservation that named no receive cannot be compared with one.
        let named = stamp.filter(|s| !reserved || s.receive_generation != 0);
        let class = match (receive_generation, named) {
            (None, _) if reserved => ReleaseAnomalyClass::UnboundReserved,
            (None, _) if state == SLOT_RELEASED => ReleaseAnomalyClass::UnboundReleased,
            (None, _) => return None,
            (Some(_), None) if reserved => ReleaseAnomalyClass::ReservedUnestablished,
            (Some(_), None) => return None,
            (Some(ending), Some(slot)) => {
                use core::cmp::Ordering::{Equal, Greater, Less};
                let order = (slot.waiter == waiter).then(|| slot.receive_generation.cmp(&ending));
                match (state, order) {
                    (_, Some(Greater)) => ReleaseAnomalyClass::LaterReceive,
                    (SLOT_RESERVED | SLOT_INTERRUPTED, Some(Equal)) => {
                        ReleaseAnomalyClass::ReservedSameReceive
                    }
                    (SLOT_RESERVED | SLOT_INTERRUPTED, _) => {
                        ReleaseAnomalyClass::ReservedOtherReceive
                    }
                    (SLOT_COMMITTED, Some(Less)) => ReleaseAnomalyClass::CommittedOtherReceive,
                    (SLOT_CONSUMED | SLOT_RETIRED, Some(Less)) => {
                        ReleaseAnomalyClass::SpentOtherReceive
                    }
                    (SLOT_RELEASED, Some(Equal)) => ReleaseAnomalyClass::DuplicateSameReceive,
                    (SLOT_RELEASED, Some(Less)) => ReleaseAnomalyClass::DuplicateOtherReceive,
                    (SLOT_RELEASED, None) => ReleaseAnomalyClass::DuplicateOtherWaiter,
                    _ => return None,
                }
            }
        };
        Some(ReleaseAnomaly {
            class,
            slot_seq: stamp.map_or(0, |s| s.seq),
            slot_waiter: stamp.map_or(AckWaiter::new(0, 0), |s| s.waiter),
            slot_receive_generation: stamp.map_or(0, |s| s.receive_generation),
            release_waiter: waiter,
            release_receive_generation: receive_generation.unwrap_or(0),
        })
    }

    /// IPC-LEASE1 — the deferred retirement: `Consumed → Retired` for exactly publication `seq`.
    ///
    /// Called when a waiter claim that deferred its retirement ([`Self::release_holding`]) settles
    /// as delivered or abandoned. Uncounted: the removal it completes was already counted. A slot
    /// that has moved on — re-reserved for the endpoint's next receive, or re-armed — is left
    /// exactly as found. Returns whether this call retired the publication.
    pub(crate) fn retire_consumed(&self, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        for slot in self.slots.iter() {
            let observed = slot.word();
            if word_state(observed) == SLOT_CONSUMED
                && slot.seq.load(Ordering::Relaxed) == seq
                && slot
                    .word
                    .compare_exchange(
                        observed,
                        pack(word_generation(observed), SLOT_RETIRED),
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
            {
                return true;
            }
        }
        false
    }

    fn release_inner(
        &self,
        endpoint: AckEndpoint,
        waiter: AckWaiter,
        held_seq: Option<u64>,
        receive_generation: Option<u64>,
    ) -> (AckRelease, Option<ReleaseAnomaly>) {
        let Some(slot) = self.slot_for(endpoint.index) else {
            return (AckRelease::Absent, None);
        };
        // BL3c: one observed word, and an exchange of exactly that word — see `consume`. A stale
        // release can no longer retire a later incarnation of the same endpoint index.
        loop {
            let observed = slot.word();
            #[cfg(test)]
            race_hook::fire("release_observed");
            let state = word_state(observed);
            // No pair for this endpoint: the ordinary case for the vast majority of waiter
            // removals. Deliberately uncounted — this runs on every endpoint waiter removal.
            if state == SLOT_VACANT {
                return (AckRelease::Absent, None);
            }
            // IPC-SEAL2: every decision below uses the identity stamped for exactly `observed`.
            let identity = slot.identity(observed);
            let stamp = match identity {
                SlotIdentity::Moved => continue,
                SlotIdentity::Stamped(stamp) => Some(stamp),
                SlotIdentity::Stamping => None,
            };
            if stamp.is_some_and(|s| s.endpoint_generation != endpoint.generation) {
                self.stale_generation_rejections
                    .fetch_add(1, Ordering::Release);
                return (AckRelease::StaleGeneration, None);
            }
            let anomaly = Self::classify_release(state, identity, waiter, receive_generation);
            if is_reserved_state(state) {
                // The publisher still owns this slot and will commit or cancel it. It verifies the
                // live receive and commits inside ONE IPC-lock section (IPC-LEASE1), and this
                // removal holds the same lock, so a removal that lands here precedes that section:
                // the verify fails and the publisher cancels. Nothing is released.
                //
                // IPC-SEAL2: that cancellation is an obligation, so it is recorded in the word: the
                // first removal to meet the reservation moves it to `Interrupted`, and whoever
                // resolves the reservation learns it from the same word it exchanges.
                if state == SLOT_RESERVED {
                    if slot
                        .word
                        .compare_exchange(
                            observed,
                            pack(word_generation(observed), SLOT_INTERRUPTED),
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_err()
                    {
                        continue;
                    }
                    self.interruptions.fetch_add(1, Ordering::Release);
                }
                return (AckRelease::NotCommitted, anomaly);
            }
            let stamp_waiter = stamp.map(|s| s.waiter);
            // Terminal states are checked BEFORE the waiter compare: a spent lease is reported
            // as spent, never as a foreign one.
            match state {
                SLOT_CONSUMED => {
                    // The direct edge won. Expected — every successful direct delivery consumes
                    // the acknowledgement and then removes the waiter it delivered to.
                    //
                    // IPC-LEASE1: the removal now RETIRES the consumed acknowledgement for this
                    // exact waiter (`Consumed → Retired`, one compare-exchange of the observed
                    // word), so a later `restore` of the same publication refuses: the receive it
                    // described is gone. The holder's own claim defers it (see
                    // `release_holding`). The count is unchanged in every branch — it is what a
                    // release on a consumed slot has always counted.
                    if stamp_waiter == Some(waiter)
                        && held_seq != stamp.map(|s| s.seq)
                        && slot
                            .word
                            .compare_exchange(
                                observed,
                                pack(word_generation(observed), SLOT_RETIRED),
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_err()
                    {
                        // The word moved under us: re-decide against what the slot holds now.
                        continue;
                    }
                    self.releases_after_consume.fetch_add(1, Ordering::Release);
                    return (AckRelease::AlreadyConsumed, anomaly);
                }
                SLOT_RETIRED => {
                    // Already consumed and retired: counted as a release on a consumed slot
                    // always was, and nothing is left to retire.
                    self.releases_after_consume.fetch_add(1, Ordering::Release);
                    return (AckRelease::AlreadyConsumed, anomaly);
                }
                // Already ended. Which receive's lease it was is the class's business.
                SLOT_RELEASED => return (AckRelease::AlreadyReleased, anomaly),
                SLOT_COMMITTED => {}
                _ => return (AckRelease::Absent, None),
            }
            if stamp_waiter != Some(waiter) {
                self.foreign_waiter_rejections
                    .fetch_add(1, Ordering::Release);
                return (AckRelease::ForeignWaiter, None);
            }
            let seq = stamp.map_or(0, |s| s.seq);
            // Exactly-once, of exactly the incarnation observed: whichever CPU wins this exchange
            // ends the lease; a loser re-reads and reports what it finds.
            if slot
                .word
                .compare_exchange(
                    observed,
                    pack(word_generation(observed), SLOT_RELEASED),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                #[cfg(test)]
                race_hook::fire("release_transitioned");
                // BL3c: nothing is written to the slot after the exchange. The departed waiter's
                // identity and destination pointers used to be wiped here, but a `Released` slot
                // may be re-reserved the moment the exchange lands, and that wipe then erased the
                // NEXT incarnation's freshly stamped waiter. A released slot's fields are inert —
                // `consume`, `snapshot` and `restore` all refuse `Released` — and the next
                // reservation overwrites every one of them.
                self.releases.fetch_add(1, Ordering::Release);
                self.live.fetch_sub(1, Ordering::Release);
                return (AckRelease::Released(seq), anomaly);
            }
            // The word moved under us: re-decide against what the slot holds now.
        }
    }

    /// Re-arm a consumed acknowledgement for a retryable rollback of the SAME publication.
    ///
    /// Matching is by publication sequence, so a superseded publication (the slot was
    /// released and re-used, or a newer commit assigned a fresh sequence) can never be
    /// restored — the stale acknowledgement stays consumed and is discarded.
    ///
    /// IPC-LEASE1: only `Consumed` is restorable. A `Retired` publication — its receive's waiter
    /// was removed after the consumption — is refused, whatever the sequence: the receive is gone.
    pub(crate) fn restore(&self, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        // IPC-LEASE1: the restorer has decided to re-arm and holds no lock; a removal or
        // re-block racing the restore lands here.
        #[cfg(test)]
        race_hook::fire("restore_entered");
        for slot in self.slots.iter() {
            // BL3c: the exchange is of the exact word whose sequence was matched, so a slot
            // recycled in between is never re-armed with a superseded publication.
            let observed = slot.word();
            if word_state(observed) != SLOT_CONSUMED || slot.seq.load(Ordering::Relaxed) != seq {
                continue;
            }
            // IPC-SEAL2: bracketed (see `restores_begun`). The fence keeps the exchange from
            // becoming visible before the count that announces it.
            self.restores_begun.fetch_add(1, Ordering::Relaxed);
            fence(Ordering::Release);
            if slot
                .word
                .compare_exchange(
                    observed,
                    pack(word_generation(observed), SLOT_COMMITTED),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                #[cfg(test)]
                race_hook::fire("restore_transitioned");
                // Back from spent to live: the occupancy counter follows the state, and the
                // re-arm is counted because the lease will reach a terminal edge again
                // (IPC-ACCOUNT1). Only the exchange that won gets here.
                self.restores.fetch_add(1, Ordering::Release);
                self.live.fetch_add(1, Ordering::Release);
                return true;
            }
            self.restores_lost.fetch_add(1, Ordering::Release);
        }
        false
    }

    /// The committed (or already consumed) acknowledgement for this endpoint incarnation,
    /// without transferring ownership. `None` for an absent, stale or still-reserved pair.
    pub(crate) fn snapshot(&self, endpoint: AckEndpoint) -> Option<AckFields> {
        let slot = self.slot_for(endpoint.index)?;
        if slot.endpoint_generation.load(Ordering::Relaxed) != endpoint.generation {
            return None;
        }
        match slot.state() {
            SLOT_COMMITTED | SLOT_CONSUMED | SLOT_RETIRED => Some(slot.fields(endpoint.index)),
            _ => None,
        }
    }

    /// True iff an unconsumed committed acknowledgement is present for this endpoint
    /// incarnation.
    pub(crate) fn is_claimable(&self, endpoint: AckEndpoint) -> bool {
        let Some(slot) = self.slot_for(endpoint.index) else {
            return false;
        };
        slot.endpoint_generation.load(Ordering::Relaxed) == endpoint.generation
            && slot.state() == SLOT_COMMITTED
    }

    /// The publication sequence of the pair held for this endpoint incarnation, or 0.
    pub(crate) fn commit_seq(&self, endpoint: AckEndpoint) -> u64 {
        let Some(slot) = self.slot_for(endpoint.index) else {
            return 0;
        };
        if slot.endpoint_generation.load(Ordering::Relaxed) != endpoint.generation {
            return 0;
        }
        match slot.state() {
            SLOT_COMMITTED | SLOT_CONSUMED | SLOT_RETIRED => slot.seq.load(Ordering::Relaxed),
            _ => 0,
        }
    }

    /// Forcibly return the slot holding this endpoint index to `Vacant`, whatever its
    /// state, wiping every identity. Returns `true` if a slot was released.
    ///
    /// This is NOT part of the pair lifecycle — a live pair must resolve through
    /// consume/cancel. It exists so a store can be recycled for a fresh pair on the same
    /// endpoint index (hosted fixtures) without resetting counters.
    #[allow(dead_code)]
    pub(crate) fn release_endpoint_index(&self, endpoint_index: usize) -> bool {
        let Some(slot) = self.slot_for(endpoint_index) else {
            return false;
        };
        if slot.state() == SLOT_VACANT {
            return false;
        }
        // A LIVE pair being force-dropped must keep the occupancy counter honest.
        if slot.is_live() {
            self.live.fetch_sub(1, Ordering::Relaxed);
        }
        self.release_slot(endpoint_index);
        true
    }

    /// Return one slot to `Vacant`, wiping every identity and invalidating any outstanding
    /// reservation token for it.
    fn release_slot(&self, index: usize) {
        self.unreserved_generations.fetch_add(1, Ordering::Relaxed);
        self.slots[index].vacate_bumped();
    }

    // ── Introspection ────────────────────────────────────────────────────────────────
    //
    // Counters and probes over the store's state. Production reads only the two refusal
    // counters (through `overwrite_fuse_count` / `capacity_refusal_count` on the ack
    // modules) and `live_pair_count`; the rest exist so the hosted lifecycle tests and
    // races can assert leak-freedom and rejection classification directly. They are part of
    // the store's contract, not scaffolding, so they stay compiled in every build.

    /// The endpoint incarnation of the store's SINGLE occupied slot, when exactly one slot
    /// is occupied; `None` for zero or more than one.
    ///
    /// Test support only: it lets a wiring fixture that publishes exactly one pair address
    /// that pair through the ordinary endpoint-keyed API without re-deriving the endpoint
    /// identity. It is not an ambient lookup — a store holding two pairs returns `None`.
    #[allow(dead_code)]
    pub(crate) fn sole_pair_endpoint(&self) -> Option<AckEndpoint> {
        let mut found = None;
        for (index, slot) in self.slots.iter().enumerate() {
            if slot.state() == SLOT_VACANT {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some(slot.endpoint(index));
        }
        found
    }

    /// The LIVE lease this endpoint index holds, as `(endpoint_generation, waiter)`.
    ///
    /// `None` when the slot is vacant or spent. Used by the independent waiter census to
    /// compare the store's leases against the authoritative endpoint receive-waiter table.
    pub(crate) fn live_lease_at(&self, endpoint_index: usize) -> Option<(u64, AckWaiter)> {
        self.live_lease_receive_at(endpoint_index)
            .map(|(generation, waiter, _)| (generation, waiter))
    }

    /// IPC-LEASE1 — [`Self::live_lease_at`] plus the receive generation the lease was published
    /// for (0 while still `Reserved`: the publisher has not committed which receive it binds).
    pub(crate) fn live_lease_receive_at(
        &self,
        endpoint_index: usize,
    ) -> Option<(u64, AckWaiter, u64)> {
        let slot = self.slot_for(endpoint_index)?;
        let state = slot.state();
        if !is_reserved_state(state) && state != SLOT_COMMITTED {
            return None;
        }
        Some((
            slot.endpoint_generation.load(Ordering::Relaxed),
            slot.waiter(),
            if state == SLOT_COMMITTED {
                slot.receive_generation.load(Ordering::Relaxed)
            } else {
                0
            },
        ))
    }

    /// IPC-LEASE1 — the state of publication `seq` in the slot serving `endpoint_index`, by name,
    /// or `"superseded"` when the slot now holds another publication. Read-only and uncounted;
    /// the live witness's evidence of what a removal left behind.
    #[cfg_attr(not(feature = "ipc-lease1-witness"), allow(dead_code))]
    pub(crate) fn publication_state(&self, endpoint_index: usize, seq: u64) -> &'static str {
        let Some(slot) = self.slot_for(endpoint_index) else {
            return "absent";
        };
        let word = slot.word();
        if slot.seq.load(Ordering::Relaxed) != seq {
            return "superseded";
        }
        match word_state(word) {
            SLOT_VACANT => "vacant",
            SLOT_RESERVED => "reserved",
            SLOT_INTERRUPTED => "interrupted",
            SLOT_COMMITTED => "committed",
            SLOT_CONSUMED => "consumed",
            SLOT_RELEASED => "released",
            SLOT_RETIRED => "retired",
            _ => "unknown",
        }
    }

    /// Number of live slots that share an endpoint incarnation with another live slot.
    ///
    /// Structurally always 0 — one slot per endpoint index means an index cannot appear
    /// twice — but computed by an actual scan rather than asserted, so a future change to the
    /// slot mapping that reintroduced sharing would be caught by the census rather than
    /// silently producing two leases for one waiter.
    pub(crate) fn duplicate_live_incarnations(&self) -> usize {
        let mut duplicates = 0;
        for (i, a) in self.slots.iter().enumerate() {
            if !a.is_live() {
                continue;
            }
            let ag = a.endpoint_generation.load(Ordering::Relaxed);
            for (j, b) in self.slots.iter().enumerate() {
                if j <= i || !b.is_live() {
                    continue;
                }
                // Slot position IS the endpoint index, so equal positions are impossible;
                // this compares the full incarnation regardless.
                if i == j && ag == b.endpoint_generation.load(Ordering::Relaxed) {
                    duplicates += 1;
                }
            }
        }
        duplicates
    }

    /// Number of slots holding a live (reserved or committed) pair.
    pub(crate) fn live_pair_count(&self) -> usize {
        self.live.load(Ordering::Acquire)
    }

    /// The same count, derived by scanning the slots themselves.
    ///
    /// The incremental counter is what production reads (the table is one slot per endpoint
    /// index, so a scan is O(table) and reservation is on the blocking-recv path). This is the
    /// independent derivation the tests compare it against, so a missed increment or
    /// decrement on any transition is caught rather than silently skewing every occupancy
    /// reading and the high-watermark with it.
    pub(crate) fn live_pair_count_scan(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_live()).count()
    }

    /// Number of slots holding a published, not-yet-consumed acknowledgement.
    #[allow(dead_code)]
    pub(crate) fn committed_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.state() == SLOT_COMMITTED)
            .count()
    }

    /// Number of slots holding a reservation that has not published.
    #[allow(dead_code)]
    pub(crate) fn reserved_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| is_reserved_state(slot.state()))
            .count()
    }

    /// Number of slots occupied by anything at all (live or consumed) — the leak probe.
    #[allow(dead_code)]
    pub(crate) fn occupied_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.state() != SLOT_VACANT)
            .count()
    }

    /// True iff no slot retains this waiter incarnation in any state — the waiter-leak
    /// probe for a rolled-back pair.
    #[allow(dead_code)]
    pub(crate) fn waiter_is_absent(&self, waiter: AckWaiter) -> bool {
        self.slots.iter().all(|slot| {
            // BL3c: a `Released` slot keeps the departed waiter's identity inertly (see
            // `release`), so it no longer retains that waiter in any sense that matters.
            matches!(slot.state(), SLOT_VACANT | SLOT_RELEASED | SLOT_RETIRED)
                || slot.waiter() != waiter
        })
    }

    /// Reservations refused because every slot was occupied.
    pub(crate) fn capacity_refusal_count(&self) -> u64 {
        self.capacity_refusals.load(Ordering::Acquire)
    }

    /// Reservations refused because the endpoint already owned a live pair — the
    /// fail-closed successor of the single-slot overwrite fuse. Must be 0 in the sealed
    /// oracle boot.
    pub(crate) fn endpoint_live_refusal_count(&self) -> u64 {
        self.endpoint_live_refusals.load(Ordering::Acquire)
    }

    /// Consumptions rejected because the endpoint generation did not match.
    #[allow(dead_code)]
    pub(crate) fn stale_generation_rejection_count(&self) -> u64 {
        self.stale_generation_rejections.load(Ordering::Acquire)
    }

    /// Consumptions rejected because the waiter incarnation did not match.
    #[allow(dead_code)]
    pub(crate) fn foreign_waiter_rejection_count(&self) -> u64 {
        self.foreign_waiter_rejections.load(Ordering::Acquire)
    }

    /// Consumptions and releases that met a pair not published yet — the long-standing total,
    /// now the sum of its classes (IPC-SEAL2), so it cannot disagree with them. Not a verdict: a
    /// probe, an entitled consumer and a removal mean different things.
    pub(crate) fn not_committed_rejection_count(&self) -> u64 {
        self.observe().not_committed()
    }

    /// Consumptions rejected because the pair was already consumed.
    #[allow(dead_code)]
    pub(crate) fn duplicate_consume_rejection_count(&self) -> u64 {
        self.duplicate_consume_rejections.load(Ordering::Acquire)
    }

    /// Total successful reservations (the reserve half of the lifecycle).
    #[allow(dead_code)]
    pub(crate) fn reserve_count(&self) -> u64 {
        self.reserves.load(Ordering::Acquire)
    }

    /// Highest simultaneous live-pair occupancy observed. Bounded by
    /// [`DIRECT_ACK_STORE_CAPACITY`].
    #[allow(dead_code)]
    pub(crate) fn occupancy_high_watermark(&self) -> usize {
        self.occupancy_high_watermark.load(Ordering::Acquire)
    }

    /// Total successful publications.
    #[allow(dead_code)]
    pub(crate) fn commit_count(&self) -> u64 {
        self.commits.load(Ordering::Acquire)
    }

    /// Total successful ownership transfers.
    #[allow(dead_code)]
    pub(crate) fn consume_count(&self) -> u64 {
        self.consumes.load(Ordering::Acquire)
    }

    /// Total leases retired through the non-direct terminal edge.
    pub(crate) fn release_count(&self) -> u64 {
        self.releases.load(Ordering::Acquire)
    }

    /// Releases that found the pair already consumed by the direct edge. Benign — one per
    /// successful direct delivery — and the bridge term in the terminal balance.
    pub(crate) fn release_after_consume_count(&self) -> u64 {
        self.releases_after_consume.load(Ordering::Acquire)
    }

    /// Releases that met a lease already released — the long-standing total, now the sum of its
    /// classes (IPC-SEAL2). Not a verdict: only a second release of the SAME receive is a defect.
    pub(crate) fn duplicate_release_rejection_count(&self) -> u64 {
        self.observe().duplicate_release()
    }

    /// Read every counter and every slot once.
    ///
    /// One pass is not atomic. [`StoreObservation`] states what two equal passes prove and which
    /// equations then exclude an update that was half recorded. The restore bracket is read at
    /// the two ends of the pass — completions first, beginnings last — so that equal passes also
    /// bound every restore.
    pub(crate) fn observe(&self) -> StoreObservation {
        let get = |counter: &AtomicU64| counter.load(Ordering::Acquire);
        let restores = get(&self.restores);
        let restores_lost = get(&self.restores_lost);
        let mut slots = SlotCensus::default();
        for slot in &self.slots {
            slots.add(slot.word());
        }
        StoreObservation {
            slots,
            reserves: get(&self.reserves),
            commits: get(&self.commits),
            consumes: get(&self.consumes),
            releases: get(&self.releases),
            releases_after_consume: get(&self.releases_after_consume),
            cancels: get(&self.cancels),
            restores,
            restores_lost,
            live: self.live.load(Ordering::Acquire) as u64,
            high_watermark: self.occupancy_high_watermark.load(Ordering::Acquire) as u64,
            capacity_refusals: get(&self.capacity_refusals),
            endpoint_live_refusals: get(&self.endpoint_live_refusals),
            stale_generation: get(&self.stale_generation_rejections),
            foreign_waiter: get(&self.foreign_waiter_rejections),
            duplicate_consume: get(&self.duplicate_consume_rejections),
            crossed_terminal: get(&self.crossed_terminal_rejections),
            spent_probes: get(&self.spent_probes),
            probes_of_reserved: get(&self.probes_of_reserved),
            entitled_of_reserved: get(&self.entitled_of_reserved),
            interruptions: get(&self.interruptions),
            cancels_after_removal: get(&self.cancels_after_removal),
            commits_after_removal: get(&self.commits_after_removal),
            release_anomalies: core::array::from_fn(|i| get(&self.release_anomalies[i])),
            markers_suppressed: get(&self.anomaly_markers_suppressed),
            unreserved_generations: get(&self.unreserved_generations),
            restores_begun: get(&self.restores_begun),
        }
    }

    /// Whether the slot serving `endpoint_index` names exactly this receive, in whatever state —
    /// i.e. a publication for it was at least begun. Uncounted; the waiter census uses it to tell
    /// a lease that was LOST from one whose publisher has not reserved yet.
    pub(crate) fn names_receive(
        &self,
        endpoint: AckEndpoint,
        waiter: AckWaiter,
        receive_generation: u64,
    ) -> bool {
        let Some(slot) = self.slot_for(endpoint.index) else {
            return false;
        };
        let observed = slot.word();
        word_state(observed) != SLOT_VACANT
            && matches!(slot.identity(observed), SlotIdentity::Stamped(s)
                if s.endpoint_generation == endpoint.generation
                    && s.waiter == waiter
                    && s.receive_generation == receive_generation)
    }

    /// Consumptions refused because the lease had already ended through the non-direct edge.
    /// The mutual-exclusion counter.
    pub(crate) fn crossed_terminal_rejection_count(&self) -> u64 {
        self.crossed_terminal_rejections.load(Ordering::Acquire)
    }

    /// Endpoint-keyed probes that found this endpoint's previous lease already spent — the
    /// ordinary "server between requests" state. Reported, never a fuse.
    pub(crate) fn spent_probe_count(&self) -> u64 {
        self.spent_probes.load(Ordering::Acquire)
    }

    /// Number of slots holding a lease that has been released (spent, never consumed).
    pub(crate) fn released_pair_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.state() == SLOT_RELEASED)
            .count()
    }

    /// Total cancelled reservations.
    #[allow(dead_code)]
    pub(crate) fn cancel_count(&self) -> u64 {
        self.cancels.load(Ordering::Acquire)
    }

    /// Consumed leases successfully re-armed for the same live receive (IPC-ACCOUNT1).
    pub(crate) fn restore_count(&self) -> u64 {
        self.restores.load(Ordering::Acquire)
    }

    /// Mis-state the restore credit, to prove the balance reports it.
    #[cfg(test)]
    pub(crate) fn skew_restores_for_test(&self, by: i64) {
        self.restores.fetch_add(by as u64, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(index: usize, generation: u64) -> AckEndpoint {
        AckEndpoint::new(index, generation)
    }

    fn waiter(tid: u64, asid: u16) -> AckWaiter {
        AckWaiter::new(tid, asid)
    }

    fn fields(e: AckEndpoint, w: AckWaiter) -> AckFields {
        AckFields {
            endpoint: e,
            waiter: w,
            payload_user_ptr: 0x1000 + e.index,
            payload_user_len: 128,
            meta_user_ptr: 0x2000 + e.index,
            meta_user_len: 32,
            waiter_stamp: 0,
            receive_generation: 0,
        }
    }

    fn store() -> DirectAckStore {
        DirectAckStore::new()
    }

    /// Two independent pairs coexist, and each is consumed by its own exact endpoint
    /// identity — the property the single-slot store could not provide.
    #[test]
    fn two_simultaneous_pairs_coexist_and_consume_independently() {
        let s = store();
        let (e1, w1) = (ep(3, 7), waiter(11, 1));
        let (e2, w2) = (ep(4, 9), waiter(12, 2));
        let r1 = s.reserve(e1, w1).expect("first reservation");
        let r2 = s.reserve(e2, w2).expect("second reservation");
        assert_ne!(r1.slot(), r2.slot(), "distinct pairs occupy distinct slots");
        let seq1 = s.commit(r1, fields(e1, w1)).expect("commit first");
        let seq2 = s.commit(r2, fields(e2, w2)).expect("commit second");
        assert_ne!(seq1, seq2);
        assert_eq!(s.committed_count(), 2);

        // Consuming one pair leaves the other untouched and claimable.
        let (got1, got_seq1) = s.consume(e1, Some(w1)).ok().expect("consume first");
        assert_eq!(got1, fields(e1, w1));
        assert_eq!(got_seq1, seq1);
        assert!(s.is_claimable(e2), "second pair survives the first consume");
        let (got2, got_seq2) = s.consume(e2, Some(w2)).ok().expect("consume second");
        assert_eq!(got2, fields(e2, w2));
        assert_eq!(got_seq2, seq2);
        assert_eq!(s.endpoint_live_refusal_count(), 0);
        assert_eq!(s.capacity_refusal_count(), 0);
    }

    /// A pair published for one endpoint cannot be consumed through another endpoint.
    #[test]
    fn consumption_is_keyed_by_exact_endpoint_index() {
        let s = store();
        let (e1, w1) = (ep(3, 7), waiter(11, 1));
        let (e2, w2) = (ep(4, 9), waiter(12, 2));
        s.commit(s.reserve(e1, w1).unwrap(), fields(e1, w1))
            .unwrap();
        s.commit(s.reserve(e2, w2).unwrap(), fields(e2, w2))
            .unwrap();
        // Endpoint 4's consumer never receives endpoint 3's acknowledgement.
        let (got, _) = s.consume(e2, None).ok().expect("consume endpoint 4");
        assert_eq!(got.endpoint, e2);
        assert_eq!(got.waiter, w2);
        assert_eq!(s.consume(ep(5, 1), None), AckConsume::Absent);
    }

    /// A recycled endpoint slot is a different incarnation: the old generation cannot be
    /// consumed by the new one, or vice versa.
    #[test]
    fn stale_endpoint_generation_is_rejected() {
        let s = store();
        let (e, w) = (ep(3, 7), waiter(11, 1));
        s.commit(s.reserve(e, w).unwrap(), fields(e, w)).unwrap();
        assert_eq!(s.consume(ep(3, 8), None), AckConsume::StaleGeneration);
        assert_eq!(s.consume(ep(3, 6), None), AckConsume::StaleGeneration);
        assert_eq!(s.stale_generation_rejection_count(), 2);
        assert!(!s.is_claimable(ep(3, 8)));
        assert_eq!(s.snapshot(ep(3, 8)), None);
        assert_eq!(s.commit_seq(ep(3, 8)), 0);
        // The exact incarnation still works — the rejections mutated nothing.
        assert!(s.consume(e, None).ok().is_some());
    }

    /// A recycled thread id in a different address space is a different waiter incarnation
    /// and cannot consume the earlier incarnation's acknowledgement.
    #[test]
    fn foreign_waiter_incarnation_is_rejected() {
        let s = store();
        let (e, w) = (ep(3, 7), waiter(11, 1));
        s.commit(s.reserve(e, w).unwrap(), fields(e, w)).unwrap();
        assert_eq!(
            s.consume(e, Some(waiter(11, 2))),
            AckConsume::ForeignWaiter,
            "same tid, different asid is a different incarnation"
        );
        assert_eq!(s.consume(e, Some(waiter(12, 1))), AckConsume::ForeignWaiter);
        assert_eq!(s.foreign_waiter_rejection_count(), 2);
        assert!(s.is_claimable(e), "rejections leave the pair claimable");
        assert!(s.consume(e, Some(w)).ok().is_some());
    }

    /// A reservation whose fields name a different incarnation cannot publish.
    #[test]
    fn commit_requires_the_reserved_incarnation() {
        let s = store();
        let (e, w) = (ep(3, 7), waiter(11, 1));
        let r = s.reserve(e, w).unwrap();
        let err = s
            .commit(r, fields(ep(3, 8), w))
            .expect_err("endpoint generation mismatch is refused");
        assert!(matches!(err, AckCommitError::EndpointMismatch(_)));
        let r = err.into_reservation();
        let err = s
            .commit(r, fields(e, waiter(11, 2)))
            .expect_err("waiter incarnation mismatch is refused");
        assert!(matches!(err, AckCommitError::WaiterMismatch(_)));
        let r = err.into_reservation();
        assert_eq!(s.commit_count(), 0, "nothing was published");
        assert!(s.cancel(r));
        assert_eq!(s.occupied_count(), 0);
    }

    /// Exactly-once: the second consumer of the same publication gets nothing.
    #[test]
    fn duplicate_consumption_is_rejected() {
        let s = store();
        let (e, w) = (ep(3, 7), waiter(11, 1));
        s.commit(s.reserve(e, w).unwrap(), fields(e, w)).unwrap();
        assert!(s.consume(e, Some(w)).ok().is_some(), "first consume wins");
        assert_eq!(s.consume(e, Some(w)), AckConsume::AlreadyConsumed);
        assert_eq!(s.consume(e, Some(w)), AckConsume::AlreadyConsumed);
        assert_eq!(s.duplicate_consume_rejection_count(), 2);
        assert_eq!(s.consume_count(), 1, "exactly one ownership transfer");
    }

    /// A reservation is invisible: it cannot be consumed before it publishes.
    #[test]
    fn reserved_but_uncommitted_pair_is_not_consumable() {
        let s = store();
        let (e, w) = (ep(3, 7), waiter(11, 1));
        let r = s.reserve(e, w).unwrap();
        assert_eq!(s.consume(e, Some(w)), AckConsume::NotCommitted);
        assert!(!s.is_claimable(e));
        assert_eq!(s.snapshot(e), None);
        assert_eq!(s.not_committed_rejection_count(), 1);
        assert_eq!(s.reserved_count(), 1);
        s.commit(r, fields(e, w)).unwrap();
        assert!(s.consume(e, Some(w)).ok().is_some());
    }

    /// Capacity is refused at reservation time — before anything is published — and the
    /// existing pairs are untouched.
    #[test]
    fn every_endpoint_index_has_a_slot_so_capacity_cannot_be_exhausted() {
        let s = store();
        let mut seqs = [0u64; DIRECT_ACK_STORE_CAPACITY];
        // EVERY endpoint index in the table publishes simultaneously. With one slot per
        // endpoint index this is the true maximum, and it is refusal-free by construction.
        for i in 0..DIRECT_ACK_STORE_CAPACITY {
            let (e, w) = (ep(i, i as u64 + 1), waiter(100 + i as u64, 1));
            seqs[i] = s.commit(s.reserve(e, w).unwrap(), fields(e, w)).unwrap();
        }
        assert_eq!(s.live_pair_count(), DIRECT_ACK_STORE_CAPACITY);
        assert_eq!(s.live_pair_count_scan(), DIRECT_ACK_STORE_CAPACITY);
        assert_eq!(
            s.capacity_refusal_count(),
            0,
            "a full table is not an error: every endpoint index owns its own slot"
        );
        assert_eq!(s.endpoint_live_refusal_count(), 0);

        // Only an index OUTSIDE the endpoint table has no slot. That cannot arise — the
        // endpoint and waiter tables are the same length — so it is a fail-closed guard.
        let outside = ep(DIRECT_ACK_STORE_CAPACITY, 99);
        let outside_waiter = waiter(999, 3);
        assert_eq!(
            s.reserve(outside, outside_waiter),
            Err(AckReserveError::CapacityExhausted)
        );
        assert_eq!(s.capacity_refusal_count(), 1);
        assert_eq!(
            s.commit_count(),
            DIRECT_ACK_STORE_CAPACITY as u64,
            "the refused pair published nothing"
        );
        assert!(
            s.waiter_is_absent(outside_waiter),
            "a refused reservation leaves no waiter identity behind"
        );
        assert_eq!(s.consume(outside, None), AckConsume::Absent);

        // Every pair is intact and independently consumable at its own exact incarnation.
        for i in 0..DIRECT_ACK_STORE_CAPACITY {
            let (e, w) = (ep(i, i as u64 + 1), waiter(100 + i as u64, 1));
            let (got, seq) = s.consume(e, Some(w)).ok().expect("pair intact");
            assert_eq!(got, fields(e, w));
            assert_eq!(seq, seqs[i]);
        }
        assert_eq!(s.live_pair_count(), 0);
        assert_eq!(s.live_pair_count_scan(), 0);
    }

    /// A LIVE pair is the only reason a valid endpoint index is ever refused, and the refusal
    /// preserves it untouched — the fail-closed overwrite fuse.
    #[test]
    fn a_live_pair_is_the_only_refusal_for_a_valid_endpoint() {
        let s = store();
        let (e, w) = (ep(5, 2), waiter(70, 1));
        let seq = s.commit(s.reserve(e, w).unwrap(), fields(e, w)).unwrap();
        assert_eq!(
            s.reserve(e, waiter(71, 1)),
            Err(AckReserveError::EndpointAlreadyLive)
        );
        assert_eq!(s.endpoint_live_refusal_count(), 1);
        assert_eq!(s.capacity_refusal_count(), 0, "not a capacity problem");
        // The published pair is untouched.
        assert_eq!(s.commit_seq(e), seq);
        assert!(s.is_claimable(e));
        // Once SPENT, the same endpoint index re-reserves into its own slot.
        assert!(s.consume(e, Some(w)).ok().is_some());
        let r = s
            .reserve(ep(5, 3), waiter(72, 1))
            .expect("spent slot reused");
        assert_eq!(r.slot(), 5, "the same endpoint index, the same slot");
        assert_eq!(s.endpoint_live_refusal_count(), 1, "no further refusal");
    }

    /// The incrementally-maintained occupancy counter agrees with the slots on every
    /// transition — reserve, commit, cancel, consume, release and restore.
    #[test]
    fn the_live_counter_tracks_the_slots_on_every_transition() {
        let s = store();
        let check = |s: &DirectAckStore, at: &str| {
            assert_eq!(
                s.live_pair_count(),
                s.live_pair_count_scan(),
                "occupancy counter diverged from the slots after {at}"
            );
        };
        let (e0, w0) = (ep(0, 1), waiter(10, 1));
        let (e1, w1) = (ep(1, 1), waiter(11, 1));
        let (e2, w2) = (ep(2, 1), waiter(12, 1));

        let r0 = s.reserve(e0, w0).unwrap();
        check(&s, "reserve");
        s.cancel(r0);
        check(&s, "cancel");

        let seq1 = s
            .commit(s.reserve(e1, w1).unwrap(), fields(e1, w1))
            .unwrap();
        check(&s, "commit");
        assert!(s.consume(e1, Some(w1)).ok().is_some());
        check(&s, "consume");
        assert!(s.restore(seq1));
        check(&s, "restore");
        assert!(s.consume(e1, Some(w1)).ok().is_some());
        check(&s, "re-consume");

        s.commit(s.reserve(e2, w2).unwrap(), fields(e2, w2))
            .unwrap();
        check(&s, "commit 2");
        assert!(s.release(e2, w2).released_seq().is_some());
        check(&s, "release");

        // Re-reserving a spent slot must not double-count.
        s.reserve(e2, waiter(13, 1)).expect("spent slot reused");
        check(&s, "re-reserve spent");
        assert_eq!(s.live_pair_count(), 1);
    }

    /// One endpoint index never occupies two slots: a spent pair on that endpoint is
    /// recycled in place rather than duplicated, so the fresh pair is the one consumed.
    #[test]
    fn a_spent_pair_is_recycled_in_place_for_the_same_endpoint() {
        let s = store();
        let (e1, w1) = (ep(3, 7), waiter(11, 1));
        let seq1 = s
            .commit(s.reserve(e1, w1).unwrap(), fields(e1, w1))
            .unwrap();
        s.consume(e1, Some(w1))
            .ok()
            .expect("consume the first pair");
        assert_eq!(s.occupied_count(), 1);
        // A NEW incarnation of the same endpoint index.
        let (e2, w2) = (ep(3, 8), waiter(12, 2));
        let seq2 = s
            .commit(s.reserve(e2, w2).unwrap(), fields(e2, w2))
            .unwrap();
        assert_ne!(seq1, seq2);
        assert_eq!(s.occupied_count(), 1, "one endpoint index, one slot");
        // The superseded publication is gone; only the fresh incarnation is consumable.
        assert!(
            !s.restore(seq1),
            "a superseded publication cannot be restored"
        );
        assert_eq!(s.consume(e1, Some(w1)), AckConsume::StaleGeneration);
        let (got, got_seq) = s.consume(e2, Some(w2)).ok().expect("fresh pair");
        assert_eq!(got.waiter, w2);
        assert_eq!(got_seq, seq2);
    }

    /// A second live pair for the SAME endpoint is refused; the published acknowledgement
    /// survives untouched. This is the successor of the single-slot overwrite fuse.
    #[test]
    fn second_live_pair_on_one_endpoint_is_refused() {
        let s = store();
        let (e, w) = (ep(3, 7), waiter(11, 1));
        let seq = s.commit(s.reserve(e, w).unwrap(), fields(e, w)).unwrap();
        assert_eq!(
            s.reserve(e, waiter(12, 2)),
            Err(AckReserveError::EndpointAlreadyLive)
        );
        assert_eq!(s.endpoint_live_refusal_count(), 1);
        let (got, got_seq) = s.consume(e, Some(w)).ok().expect("original ack preserved");
        assert_eq!(got.waiter, w);
        assert_eq!(got_seq, seq);
        // Once consumed, the endpoint accepts a fresh pair.
        assert!(s.reserve(e, waiter(12, 2)).is_ok());
    }

    /// Cancelling a reservation leaves no slot occupied and no waiter identity readable.
    #[test]
    fn cancel_leaves_no_slot_or_waiter_leak() {
        let s = store();
        let (e, w) = (ep(3, 7), waiter(11, 1));
        let r = s.reserve(e, w).unwrap();
        assert_eq!(s.occupied_count(), 1);
        assert!(s.cancel(r));
        assert_eq!(s.occupied_count(), 0, "no slot leak");
        assert_eq!(s.live_pair_count(), 0);
        assert!(s.waiter_is_absent(w), "no waiter leak");
        assert_eq!(s.consume(e, None), AckConsume::Absent);
        assert_eq!(s.cancel_count(), 1);
        // Full capacity is available again after the rollback.
        for i in 0..DIRECT_ACK_STORE_CAPACITY {
            assert!(s.reserve(ep(i, 1), waiter(i as u64, 1)).is_ok());
        }
    }

    /// A stale reservation token (its slot was released underneath it) can neither commit
    /// nor cancel someone else's pair.
    #[test]
    fn stale_reservation_token_cannot_commit_or_cancel() {
        let s = store();
        let (e, w) = (ep(3, 7), waiter(11, 1));
        let stale = s.reserve(e, w).unwrap();
        assert!(s.release_endpoint_index(3));
        // A new pair takes the same slot.
        let (e2, w2) = (ep(3, 8), waiter(12, 2));
        let fresh = s.reserve(e2, w2).unwrap();
        assert_eq!(stale.slot(), fresh.slot(), "same physical slot");
        let err = s
            .commit(stale, fields(e, w))
            .expect_err("stale token cannot publish");
        assert!(matches!(err, AckCommitError::Stale(_)));
        assert!(
            !s.cancel(err.into_reservation()),
            "stale token cannot cancel the fresh pair"
        );
        // The fresh pair is unharmed.
        s.commit(fresh, fields(e2, w2)).unwrap();
        assert!(s.consume(e2, Some(w2)).ok().is_some());
    }

    /// Restore re-arms the SAME publication only.
    #[test]
    fn restore_rearms_only_the_same_publication() {
        let s = store();
        let (e, w) = (ep(3, 7), waiter(11, 1));
        let seq = s.commit(s.reserve(e, w).unwrap(), fields(e, w)).unwrap();
        let (_, claimed) = s.consume(e, Some(w)).ok().expect("consume");
        assert_eq!(claimed, seq);
        assert!(!s.is_claimable(e));
        assert!(s.restore(seq), "same publication is restorable");
        assert!(s.is_claimable(e));
        assert!(
            !s.restore(seq.wrapping_add(1)),
            "unknown seq is not restorable"
        );
        assert!(!s.restore(0), "the null sequence is never restorable");
        // Restoring an already-committed (unconsumed) pair is a no-op refusal.
        assert!(!s.restore(seq));
        assert!(s.consume(e, Some(w)).ok().is_some(), "re-consumable once");
    }

    /// Restore across multiple pairs re-arms exactly the matching one.
    #[test]
    fn restore_selects_the_matching_pair_among_many() {
        let s = store();
        let (e1, w1) = (ep(1, 1), waiter(11, 1));
        let (e2, w2) = (ep(2, 2), waiter(12, 1));
        let seq1 = s
            .commit(s.reserve(e1, w1).unwrap(), fields(e1, w1))
            .unwrap();
        let seq2 = s
            .commit(s.reserve(e2, w2).unwrap(), fields(e2, w2))
            .unwrap();
        s.consume(e1, Some(w1)).ok().expect("consume first");
        s.consume(e2, Some(w2)).ok().expect("consume second");
        assert!(s.restore(seq2));
        assert!(!s.is_claimable(e1), "the other pair stays consumed");
        assert!(s.is_claimable(e2));
        assert_eq!(s.commit_seq(e2), seq2);
        assert_eq!(s.commit_seq(e1), seq1, "a consumed pair keeps its sequence");
    }

    /// Reset invalidates outstanding reservations and clears every identity.
    /// IPC-LEASE1 (C) — waiter retirement after consumption is PERMANENT for restoration: the
    /// receive the acknowledgement described is gone, so a delayed `restore` of its publication
    /// must refuse, occupancy must not be charged back, and the endpoint's next receive must be
    /// able to publish.
    #[test]
    fn lease1_release_after_consume_permanently_forbids_restore() {
        let s = store();
        let (e, w) = (ep(3, 1), waiter(10, 2));
        let seq = s.commit(s.reserve(e, w).unwrap(), fields(e, w)).unwrap();
        assert!(matches!(s.consume(e, Some(w)), AckConsume::Consumed(_, q) if q == seq));
        assert_eq!(s.release(e, w), AckRelease::AlreadyConsumed);
        assert_eq!(s.release_after_consume_count(), 1);
        assert!(
            !s.restore(seq),
            "a retired receive's acknowledgement is never re-armed"
        );
        assert!(!s.is_claimable(e));
        assert_eq!(s.live_pair_count(), 0);
        assert_eq!(s.live_pair_count_scan(), 0);
        // The next receive of the same waiter publishes normally.
        let next = s.commit(s.reserve(e, w).unwrap(), fields(e, w)).unwrap();
        assert_ne!(next, seq);
        assert_eq!(s.endpoint_live_refusal_count(), 0);
        assert!(
            !s.restore(seq),
            "and the old publication still cannot be re-armed"
        );
        assert_eq!(s.commit_seq(e), next);
    }

    /// IPC-LEASE1 (D) — the opposite order: a restore that lands while the receive is still
    /// live re-arms it, and the later waiter retirement then ends the re-armed lease exactly once.
    #[test]
    fn lease1_restore_before_release_rearms_then_retires_exactly_once() {
        let s = store();
        let (e, w) = (ep(4, 1), waiter(11, 2));
        let seq = s.commit(s.reserve(e, w).unwrap(), fields(e, w)).unwrap();
        assert!(s.consume(e, Some(w)).ok().is_some());
        assert!(s.restore(seq));
        assert_eq!(s.live_pair_count(), 1);
        assert_eq!(s.release(e, w), AckRelease::Released(seq));
        assert_eq!(s.live_pair_count(), 0);
        assert_eq!(s.live_pair_count_scan(), 0);
        assert!(!s.restore(seq));
        assert_eq!(s.release(e, w), AckRelease::AlreadyReleased);
    }

    /// A publication bound to receive `receive_generation` of `w` on `e`.
    fn bound(e: AckEndpoint, w: AckWaiter, receive_generation: u64) -> AckFields {
        AckFields {
            receive_generation,
            ..fields(e, w)
        }
    }

    /// IPC-LEASE1 — the receive generation travels with the publication: what was committed is
    /// what a consumer receives, and a snapshot reports it.
    #[test]
    fn lease1_the_receive_generation_is_carried_end_to_end() {
        let s = store();
        let (e, w) = (ep(3, 1), waiter(10, 2));
        let seq = s.commit(s.reserve(e, w).unwrap(), bound(e, w, 41)).unwrap();
        assert_eq!(s.snapshot(e).map(|f| f.receive_generation), Some(41));
        assert_eq!(s.live_lease_receive_at(3), Some((seq, w, 41)));
        let (got, _) = s.consume(e, Some(w)).ok().expect("consume");
        assert_eq!(got.receive_generation, 41);
    }

    /// IPC-LEASE1 / IPC-SF05 — the ordinary release of a receive's own publication is not an
    /// anomaly, whether the lease was still committed or already consumed by the direct edge.
    #[test]
    fn lease1_own_receive_releases_are_not_anomalies() {
        let s = store();
        let (e, w) = (ep(3, 1), waiter(10, 2));
        let seq = s.commit(s.reserve(e, w).unwrap(), bound(e, w, 7)).unwrap();
        assert_eq!(
            s.release_receive(e, w, 7, None),
            (AckRelease::Released(seq), None)
        );
        let seq = s.commit(s.reserve(e, w).unwrap(), bound(e, w, 8)).unwrap();
        assert!(s.consume(e, Some(w)).ok().is_some());
        assert_eq!(
            s.release_receive(e, w, 8, None),
            (AckRelease::AlreadyConsumed, None)
        );
        assert!(!s.restore(seq), "and the removal retired it");
        for class in ReleaseAnomalyClass::ALL {
            assert_eq!(s.release_anomaly_count(class), 0, "{}", class.as_str());
        }
        assert_eq!(s.live_pair_count(), 0);
        assert_eq!(s.live_pair_count_scan(), 0);
    }

    /// IPC-LEASE1 / IPC-SF05 — each shape a receive-bound release can meet is classified and
    /// counted once, and none of them changes the transition the release always made: the
    /// classes are evidence, `duplicate_release` and `not_committed` keep counting, and `live`
    /// is never decremented twice.
    #[test]
    fn lease1_release_anomalies_are_classified_without_changing_transitions() {
        let s = store();
        let (e, w) = (ep(5, 1), waiter(20, 3));
        // A committed publication of an EARLIER receive of the same waiter.
        let seq = s.commit(s.reserve(e, w).unwrap(), bound(e, w, 9)).unwrap();
        let (result, anomaly) = s.release_receive(e, w, 10, None);
        assert_eq!(result, AckRelease::Released(seq));
        let anomaly = anomaly.expect("classified");
        assert_eq!(anomaly.class, ReleaseAnomalyClass::CommittedOtherReceive);
        assert_eq!(
            (anomaly.slot_seq, anomaly.slot_receive_generation),
            (seq, 9)
        );
        assert_eq!(anomaly.release_receive_generation, 10);
        assert_eq!(s.live_pair_count(), 0);
        // The same receive released twice; then a release naming another receive.
        let (result, anomaly) = s.release_receive(e, w, 9, None);
        assert_eq!(result, AckRelease::AlreadyReleased);
        assert_eq!(
            anomaly.map(|a| a.class),
            Some(ReleaseAnomalyClass::DuplicateSameReceive)
        );
        let (result, anomaly) = s.release_receive(e, w, 10, None);
        assert_eq!(result, AckRelease::AlreadyReleased);
        assert_eq!(
            anomaly.map(|a| a.class),
            Some(ReleaseAnomalyClass::DuplicateOtherReceive)
        );
        assert_eq!(
            s.duplicate_release_rejection_count(),
            2,
            "still counted as before"
        );
        assert_eq!(s.live_pair_count(), 0, "live is never decremented twice");
        assert_eq!(s.live_pair_count_scan(), 0);
        // A consumed publication met by a release naming another receive.
        let seq = s.commit(s.reserve(e, w).unwrap(), bound(e, w, 11)).unwrap();
        assert!(s.consume(e, Some(w)).ok().is_some());
        let (result, anomaly) = s.release_receive(e, w, 12, None);
        assert_eq!(result, AckRelease::AlreadyConsumed);
        assert_eq!(
            anomaly.map(|a| a.class),
            Some(ReleaseAnomalyClass::SpentOtherReceive)
        );
        assert!(!s.restore(seq));
        // A reservation not yet committed: the release refuses, the publisher keeps the slot.
        let r = s.reserve(e, w).unwrap();
        let (result, anomaly) = s.release_receive(e, w, 13, None);
        assert_eq!(result, AckRelease::NotCommitted);
        assert_eq!(
            anomaly.map(|a| a.class),
            Some(ReleaseAnomalyClass::ReservedUnestablished),
            "this fixture's reservation names no receive"
        );
        assert_eq!(
            s.not_committed_rejection_count(),
            1,
            "still counted as before"
        );
        assert_eq!(
            s.live_pair_count(),
            1,
            "the reservation stays the publisher's"
        );
        assert!(s.cancel(r));
        assert_eq!(s.live_pair_count(), 0);
        for (class, n) in [
            (ReleaseAnomalyClass::CommittedOtherReceive, 1),
            (ReleaseAnomalyClass::SpentOtherReceive, 1),
            (ReleaseAnomalyClass::DuplicateSameReceive, 1),
            (ReleaseAnomalyClass::DuplicateOtherReceive, 1),
            (ReleaseAnomalyClass::ReservedUnestablished, 1),
        ] {
            assert_eq!(s.release_anomaly_count(class), n, "{}", class.as_str());
        }
        // A foreign waiter's release is neither an anomaly of this receive nor a transition.
        let seq = s.commit(s.reserve(e, w).unwrap(), bound(e, w, 14)).unwrap();
        assert_eq!(
            s.release_receive(e, waiter(21, 3), 14, None),
            (AckRelease::ForeignWaiter, None)
        );
        assert_eq!(s.commit_seq(e), seq);
        assert_eq!(s.live_pair_count(), 1);
    }

    /// IPC-LEASE1 — the marker budget is bounded per boot and restored by a reset; the counters
    /// are not.
    #[test]
    fn lease1_anomaly_markers_are_bounded() {
        let s = store();
        let (benign, fatal) = (
            ReleaseAnomalyClass::ReservedSameReceive,
            ReleaseAnomalyClass::DuplicateSameReceive,
        );
        for _ in 0..RELEASE_ANOMALY_MARKERS {
            assert!(s.take_anomaly_marker(benign));
        }
        assert!(!s.take_anomaly_marker(benign));
        assert!(!s.take_anomaly_marker(benign));
        assert_eq!(s.observe().markers_suppressed, 2, "refusals are counted");
        assert!(
            s.take_anomaly_marker(fatal),
            "ordinary markers cannot spend the fatal budget"
        );
        s.reset();
        assert!(s.take_anomaly_marker(benign));
        assert_eq!(s.observe().markers_suppressed, 0);
    }

    /// IPC-LEASE1 (I, J) — slot and endpoint reuse. A publication of an earlier endpoint
    /// incarnation, or an earlier publication of the same incarnation, can never consume,
    /// restore, release or overwrite the slot's current publication.
    #[test]
    fn lease1_stale_operations_never_touch_a_reused_slot() {
        let s = store();
        let w = waiter(30, 4);
        let old = ep(6, 1);
        let seq_old = s
            .commit(s.reserve(old, w).unwrap(), bound(old, w, 3))
            .unwrap();
        assert!(s.consume(old, Some(w)).ok().is_some());
        assert_eq!(
            s.release_receive(old, w, 3, None).0,
            AckRelease::AlreadyConsumed
        );
        // The endpoint index is recycled: a new incarnation, the same waiter identity, a
        // restarted receive generation.
        let new = ep(6, 2);
        let seq_new = s
            .commit(s.reserve(new, w).unwrap(), bound(new, w, 3))
            .unwrap();
        assert!(!s.restore(seq_old), "the old publication is not re-armed");
        assert_eq!(s.consume(old, Some(w)), AckConsume::StaleGeneration);
        assert_eq!(
            s.release_receive(old, w, 3, None).0,
            AckRelease::StaleGeneration
        );
        assert_eq!(s.commit_seq(new), seq_new, "the new publication is intact");
        assert!(s.is_claimable(new));
        assert_eq!(s.live_pair_count(), 1);
        // The same incarnation, a later publication: the earlier sequence cannot restore over it
        // even once the later one is consumed.
        assert!(s.consume(new, Some(w)).ok().is_some());
        assert!(!s.restore(seq_old));
        assert!(!s.is_claimable(new));
        assert!(
            s.restore(seq_new),
            "only the slot's own publication is restorable"
        );
        assert_eq!(s.live_pair_count(), 1);
        assert_eq!(s.live_pair_count_scan(), 1);
    }

    // ── IPC-SEAL2 ────────────────────────────────────────────────────────────────────

    fn leaked() -> &'static DirectAckStore {
        std::boxed::Box::leak(std::boxed::Box::new(DirectAckStore::new()))
    }

    fn publish(s: &DirectAckStore, e: AckEndpoint, w: AckWaiter, receive: u64) -> u64 {
        s.commit(
            s.reserve_receive(e, w, receive).unwrap(),
            bound(e, w, receive),
        )
        .unwrap()
    }

    fn class_of(got: (AckRelease, Option<ReleaseAnomaly>)) -> (AckRelease, ReleaseAnomalyClass) {
        (got.0, got.1.expect("classified").class)
    }

    /// The shape both failing profiles printed: receive 34's removal beats its own publisher to
    /// the slot and meets receive 33's ended lease. Nothing is owed; the publisher then cancels.
    #[test]
    fn seal2_a_removal_before_the_reservation_meets_only_an_earlier_receive() {
        let s = store();
        let (e, w) = (ep(11, 1), waiter(10007, 9));
        publish(&s, e, w, 33);
        assert!(matches!(
            s.release_receive(e, w, 33, None),
            (AckRelease::Released(_), None)
        ));
        assert_eq!(
            class_of(s.release_receive(e, w, 34, None)),
            (
                AckRelease::AlreadyReleased,
                ReleaseAnomalyClass::DuplicateOtherReceive
            )
        );
        // The late publisher of 34.
        assert!(s.cancel(s.reserve_receive(e, w, 34).unwrap()));
        // The same against a consumed-and-retired lease.
        publish(&s, e, w, 35);
        assert!(s.consume(e, None).ok().is_some());
        assert!(s.release_receive(e, w, 35, None).1.is_none());
        assert_eq!(
            class_of(s.release_receive(e, w, 36, None)),
            (
                AckRelease::AlreadyConsumed,
                ReleaseAnomalyClass::SpentOtherReceive
            )
        );
        let o = s.observe();
        assert_eq!((o.fatal_events(), o.benign_events()), (0, 2));
        assert_eq!(o.duplicate_release(), 1, "the raw total still shows it");
        assert_eq!(o.unrecorded(), [0; 5]);
    }

    /// A removal inside the reserve → verify window. The mark is in the word, so the publisher's
    /// cancellation is known to have resolved the interrupted reservation.
    #[test]
    fn seal2_a_removal_during_the_reservation_is_resolved_by_its_cancel() {
        let s = store();
        let (e, w) = (ep(11, 1), waiter(10007, 9));
        let r = s.reserve_receive(e, w, 34).unwrap();
        assert_eq!(
            class_of(s.release_receive(e, w, 34, None)),
            (
                AckRelease::NotCommitted,
                ReleaseAnomalyClass::ReservedSameReceive
            )
        );
        // Still the publisher's, for every other operation.
        assert_eq!(
            s.reserve(e, w),
            Err(AckReserveError::EndpointAlreadyLive),
            "an interrupted reservation is still live"
        );
        assert_eq!(s.live_pair_count(), 1);
        assert_eq!(s.live_pair_count_scan(), 1);
        let open = s.observe();
        assert_eq!((open.slots.interrupted, open.interruptions), (1, 1));
        assert_eq!(
            open.cancels_after_removal, 0,
            "the obligation is still open"
        );
        // A second removal meets the same reservation: another event, not another obligation.
        assert_eq!(
            class_of(s.release_receive(e, waiter(10008, 9), 5, None)).1,
            ReleaseAnomalyClass::ReservedOtherReceive
        );
        assert!(s.cancel(r));
        let o = s.observe();
        assert_eq!(o.removals_of_reserved(), 2);
        assert_eq!((o.interruptions, o.cancels_after_removal), (1, 1));
        assert_eq!((o.fatal_events(), o.not_committed()), (0, 2));
        assert_eq!(o.unrecorded(), [0; 5]);
        assert!(!s.is_claimable(e));
    }

    /// A publication that commits after the removal of its waiter is an orphan from birth. The
    /// commit is not refused — accounting must not repair a publisher that skipped its check —
    /// but no cancel total, and no later release, can hide it.
    #[test]
    fn seal2_a_commit_after_the_removal_is_fatal_even_if_released_later() {
        let s = store();
        let (e, w) = (ep(11, 1), waiter(10007, 9));
        let r = s.reserve_receive(e, w, 34).unwrap();
        let _ = s.release_receive(e, w, 34, None);
        let seq = s.commit(r, bound(e, w, 34)).unwrap();
        assert_eq!(
            s.release_receive(e, w, 34, None),
            (AckRelease::Released(seq), None)
        );
        let o = s.observe();
        assert_eq!((o.commits_after_removal, o.fatal_events()), (1, 1));
        assert_eq!(o.unrecorded(), [0; 5], "every total balances regardless");
    }

    /// The commit's exchange and a removal's mark race for one word; both orders are exact.
    #[test]
    fn seal2_a_removal_between_the_commit_check_and_its_exchange_is_recorded() {
        let s = leaked();
        let (e, w) = (ep(4, 2), waiter(8, 1));
        let r = s.reserve_receive(e, w, 3).unwrap();
        race_hook::arm("commit_entered", move || {
            let _ = s.release_receive(e, w, 3, None);
        });
        assert!(s.commit(r, bound(e, w, 3)).is_ok());
        assert_eq!(s.observe().commits_after_removal, 1);
        // And a cancel that has begun wiping: no identity is read from the wiped fields.
        let _ = s.release_receive(e, w, 3, None);
        let r = s.reserve_receive(e, w, 4).unwrap();
        race_hook::arm("cancel_wiped", move || {
            assert_eq!(
                class_of(s.release_receive(e, w, 4, None)).1,
                ReleaseAnomalyClass::ReservedUnestablished
            );
        });
        assert!(s.cancel(r));
        let o = s.observe();
        assert_eq!(o.cancels_after_removal, 1);
        assert_eq!(
            o.stale_generation, 0,
            "a wiped generation is not a stale one"
        );
    }

    /// `reserve` makes the slot visible before it has stamped it. The previous occupant's fields
    /// are still there; none of them may be used, not even to call the reservation stale.
    #[test]
    fn seal2_an_unstamped_reservation_lends_out_no_identity() {
        let s = leaked();
        let w = waiter(8, 1);
        publish(s, ep(4, 1), w, 3);
        let _ = s.release_receive(ep(4, 1), w, 3, None);
        let e = ep(4, 2);
        race_hook::arm("reserve_transitioned", move || {
            assert_eq!(s.consume(e, None), AckConsume::NotCommitted);
            assert_eq!(
                class_of(s.release_receive(e, w, 3, None)).1,
                ReleaseAnomalyClass::ReservedUnestablished,
                "the slot still shows receive 3: that is the previous lease, not this one"
            );
        });
        assert!(s.cancel(s.reserve_receive(e, w, 9).unwrap()));
        let o = s.observe();
        assert_eq!((o.stale_generation, o.foreign_waiter), (0, 0));
        assert_eq!((o.probes_of_reserved, o.removals_of_reserved()), (1, 1));
        assert_eq!((o.interruptions, o.cancels_after_removal), (1, 1));
        assert_eq!(o.fatal_events(), 0);
    }

    /// SF04 — a probe takes nothing and is owed nothing; an entitled consumer is.
    #[test]
    fn seal2_a_probe_and_an_entitled_consume_of_a_reservation_are_different_events() {
        let s = store();
        let (e, w) = (ep(2, 1), waiter(5, 5));
        let r = s.reserve_receive(e, w, 1).unwrap();
        assert_eq!(s.consume(e, None), AckConsume::NotCommitted);
        let o = s.observe();
        assert_eq!((o.probes_of_reserved, o.fatal_events()), (1, 0));
        assert_eq!(s.consume(e, Some(w)), AckConsume::NotCommitted);
        assert_eq!(s.consume(e, Some(waiter(6, 5))), AckConsume::ForeignWaiter);
        assert_eq!(s.consume(ep(2, 2), None), AckConsume::StaleGeneration);
        let o = s.observe();
        assert_eq!((o.entitled_of_reserved, o.fatal_events()), (1, 1));
        assert_eq!(o.not_committed(), 2);
        assert!(s.commit(r, bound(e, w, 1)).is_ok());
    }

    /// SF05 — same TID everywhere; only the receive tells these apart.
    #[test]
    fn seal2_reuse_by_the_same_task_is_told_apart_by_the_receive() {
        let s = store();
        let (e, w) = (ep(9, 1), waiter(77, 7));
        publish(&s, e, w, 5);
        let _ = s.release_receive(e, w, 5, None);
        for (receive, class) in [
            (5, ReleaseAnomalyClass::DuplicateSameReceive),
            (6, ReleaseAnomalyClass::DuplicateOtherReceive),
            (4, ReleaseAnomalyClass::LaterReceive),
        ] {
            assert_eq!(
                class_of(s.release_receive(e, w, receive, None)),
                (AckRelease::AlreadyReleased, class)
            );
        }
        // The endpoint's next receiver, in a different address space with the same TID.
        assert_eq!(
            class_of(s.release_receive(e, waiter(77, 8), 5, None)).1,
            ReleaseAnomalyClass::DuplicateOtherWaiter
        );
        // A release that names no receive cannot be acquitted.
        assert_eq!(s.release(e, w), AckRelease::AlreadyReleased);
        let o = s.observe();
        assert_eq!(o.fatal_events(), 3, "same, later and unbound");
        assert_eq!(o.benign_events(), 2);
        assert_eq!(
            o.duplicate_release() + o.anomaly(ReleaseAnomalyClass::LaterReceive),
            5
        );
    }

    /// The verdict does not depend on markers: with every budget spent the classes stay exact.
    #[test]
    fn seal2_classes_survive_exhausted_markers() {
        let s = store();
        let (e, w) = (ep(9, 1), waiter(77, 7));
        publish(&s, e, w, 5);
        let _ = s.release_receive(e, w, 5, None);
        let mut printed = 0;
        for i in 0..20 {
            let (_, a) = s.release_receive(e, w, 6 + i, None);
            printed += u32::from(s.take_anomaly_marker(a.unwrap().class));
        }
        assert_eq!(printed, RELEASE_ANOMALY_MARKERS);
        for _ in 0..10 {
            let (_, a) = s.release_receive(e, w, 5, None);
            printed += u32::from(s.take_anomaly_marker(a.unwrap().class));
        }
        assert_eq!(printed, 2 * RELEASE_ANOMALY_MARKERS);
        let o = s.observe();
        assert_eq!(o.anomaly(ReleaseAnomalyClass::DuplicateOtherReceive), 20);
        assert_eq!(o.anomaly(ReleaseAnomalyClass::DuplicateSameReceive), 10);
        assert_eq!(o.markers_suppressed, 30 - 16);
    }

    #[test]
    fn seal2_a_reservation_commits_only_the_receive_it_named() {
        let s = store();
        let (e, w) = (ep(1, 1), waiter(3, 3));
        let r = s.reserve_receive(e, w, 8).unwrap();
        let err = s.commit(r, bound(e, w, 9)).expect_err("another receive");
        assert!(matches!(err, AckCommitError::ReceiveMismatch(_)));
        assert!(s.cancel(err.into_reservation()));
        // A stale token: the slot has been cancelled and re-reserved since.
        let stale = s.reserve_receive(e, w, 10).unwrap();
        assert!(s.release_endpoint_index(1));
        let next = s.reserve_receive(e, w, 11).unwrap();
        let err = s.commit(stale, bound(e, w, 10)).expect_err("stale");
        assert!(!s.cancel(err.into_reservation()), "nor can it cancel");
        assert!(s.commit(next, bound(e, w, 11)).is_ok());
        assert_eq!(
            s.observe().unrecorded(),
            [0, 1, 1, 0, 0],
            "the force-dropped reservation never resolved, and the books say so"
        );
    }

    /// A field read that straddles a reuse is discarded, not attributed.
    #[test]
    fn seal2_an_identity_read_belongs_to_its_word_or_to_nothing() {
        let s = store();
        let (e, w) = (ep(1, 1), waiter(3, 3));
        publish(&s, e, w, 1);
        let old = s.slots[1].word();
        assert!(matches!(s.slots[1].identity(old), SlotIdentity::Stamped(i)
            if i.receive_generation == 1 && i.waiter == w));
        assert!(s.names_receive(e, w, 1) && !s.names_receive(e, w, 2));
        let _ = s.release_receive(e, w, 1, None);
        let _next = s.reserve_receive(ep(1, 2), waiter(4, 4), 9).unwrap();
        assert!(matches!(s.slots[1].identity(old), SlotIdentity::Moved));
        assert!(!s.slots[1].still(old));
    }

    /// Two equal readings do not make an observation: a writer paused after its exchange and before
    /// its counts holds still for both. Each transition is stopped exactly there, and the slots
    /// give it away.
    #[test]
    fn seal2_every_paused_writer_shows_between_the_slots_and_the_counters() {
        let s = leaked();
        let (e, w) = (ep(1, 1), waiter(3, 3));
        let paused = |site: &'static str, gap: usize| {
            race_hook::arm(site, move || {
                let (a, b) = (s.observe(), s.observe());
                assert_eq!(a, b, "{site}: both readings agree");
                assert_eq!(a.unrecorded()[gap], 1, "{site}: {:?}", a.unrecorded());
            });
        };
        let settled = || assert_eq!(s.observe().unrecorded(), [0; 5]);
        paused("reserve_transitioned", 0);
        let r = s.reserve_receive(e, w, 1).unwrap();
        settled();
        paused("cancel_transitioned", 1);
        assert!(s.cancel(r));
        settled();
        let r = s.reserve_receive(e, w, 2).unwrap();
        paused("commit_transitioned", 1);
        let seq = s.commit(r, bound(e, w, 2)).unwrap();
        settled();
        paused("consume_transitioned", 2);
        assert!(s.consume(e, None).ok().is_some());
        settled();
        paused("restore_transitioned", 3);
        assert!(s.restore(seq));
        settled();
        paused("release_transitioned", 2);
        assert!(s.release_receive(e, w, 2, None).0.released_seq().is_some());
        settled();
    }

    /// Two writers paused at once must not cancel each other out. A consume and a restore move the
    /// committed population by −1 and +1; a reservation and a cancellation do it to the reserved
    /// one, and a naive sum over the counters reads zero. Every gap keeps its own sign.
    #[test]
    fn seal2_overlapping_paused_writers_do_not_hide_each_other() {
        let s = leaked();
        let w = waiter(3, 3);
        let (a, b) = (ep(1, 1), ep(2, 1));
        publish(s, a, w, 1);
        let seq_b = publish(s, b, w, 1);
        assert!(s.consume(b, None).ok().is_some());
        race_hook::arm("consume_transitioned", move || {
            race_hook::arm("restore_transitioned", move || {
                let o = s.observe();
                assert_eq!(o, s.observe());
                let gaps = o.unrecorded();
                assert_eq!(
                    o.commits + o.restores,
                    o.consumes + o.releases + o.slots.committed,
                    "the counters alone are fooled"
                );
                assert_eq!((gaps[2], gaps[3]), (1, 1), "{gaps:?}");
            });
            assert!(s.restore(seq_b));
        });
        assert!(s.consume(a, None).ok().is_some());
        let r = s.reserve_receive(ep(3, 1), w, 1).unwrap();
        race_hook::arm("cancel_transitioned", move || {
            race_hook::arm("reserve_transitioned", move || {
                let o = s.observe();
                let gaps = o.unrecorded();
                assert_eq!(
                    o.reserves,
                    o.commits + o.cancels + o.slots.in_flight(),
                    "the counters alone are fooled"
                );
                assert_eq!((gaps[0], gaps[1]), (1, 1), "{gaps:?}");
            });
            let _ = s.reserve_receive(ep(4, 1), w, 1);
        });
        assert!(s.cancel(r));
        assert_eq!(s.observe().unrecorded(), [0; 5]);
    }

    /// A slot that leaves and returns to the same word between two readings (consume, then restore)
    /// is not "unchanged": the bracket moved.
    #[test]
    fn seal2_a_slot_that_returns_to_the_same_word_is_not_unchanged() {
        let s = store();
        let (e, w) = (ep(1, 1), waiter(3, 3));
        let seq = publish(&s, e, w, 1);
        let before = s.observe();
        assert!(s.consume(e, None).ok().is_some());
        assert!(s.restore(seq));
        let after = s.observe();
        assert_eq!(before.slots, after.slots, "every slot word is the same");
        assert_ne!(before, after);
        assert_eq!(s.observe().unrecorded(), [0; 5]);
    }

    #[test]
    fn reset_clears_state_and_invalidates_tokens() {
        let s = store();
        let (e, w) = (ep(3, 7), waiter(11, 1));
        let r = s.reserve(e, w).unwrap();
        s.reset();
        assert_eq!(s.occupied_count(), 0);
        assert!(s.waiter_is_absent(w));
        let err = s
            .commit(r, fields(e, w))
            .expect_err("token did not survive");
        assert!(matches!(err, AckCommitError::Stale(_)));
        assert!(!s.cancel(err.into_reservation()));
        assert_eq!(s.commit_count(), 0);
    }
}
