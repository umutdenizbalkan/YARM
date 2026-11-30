// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! STORAGE-TRANSPORT1 — the server side of a registered buffer, shared by blkcache (client
//! buffers) and the block service (blkcache's staging buffer). Wire records: `regio_abi`.
//!
//! A registration is bound to its owner — the `(thread-group id, incarnation)` NR 21 op 0 returns
//! for the reply capability of the `REG_BEGIN` request — and to a generation, a direction and a
//! length. The region itself arrives on the server's admin endpoint and is accepted only if it
//! carries the single-use ticket the `REG_BEGIN` reply gave that owner (see `regio_abi`).
//!
//! # Lifetime
//!
//! * `UNREGISTER` releases the server's mapping and capability (NR 4 `(cap, 0, 0)`) and advances
//!   the generation, so every later request naming the old `(reg_id, generation)` is `Stale`.
//! * The owner's own release (NR 4 explicit form on its object) revokes the server's copy and
//!   unmaps it. The server checks its copy is still live before every use; a revoked copy retires
//!   the registration (`Stale`) instead of faulting the server.
//! * An owner that exits is found by [`RegTable::sweep_dead`] (NR 21 op 1), which releases its
//!   registrations; the object is reclaimed once the owner's reap releases the owner's capability.
//! * The servers are single-threaded and handle a request to completion, so a registration is never
//!   in use while an `UNREGISTER` runs. A downstream completion that is late never targets a
//!   client buffer: it targets blkcache's staging slot, which stays quarantined until it arrives.

use yarm_ipc_abi::regio_abi::{
    REG_DIR_READ_INTO, REG_MAX_PAGES, REG_PAGE_BYTES, RegStatus, reg_direction_ok, reg_len_ok,
};

/// The process a registration belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    pub tgid: u64,
    pub incarnation: u64,
}

/// What a probe of the admin endpoint found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    Region { cap: u64, len: u64 },
    Inline,
}

/// The kernel operations a registration table needs. Production: [`SyscallRegOs`].
pub trait RegOs {
    /// Take one queued message off the admin endpoint into `window` (NR 5, deadline 0).
    fn probe_region(
        &mut self,
        window: usize,
        window_len: usize,
        write: bool,
    ) -> Result<Option<Probe>, ()>;
    /// The registration ticket at the start of a mapped region.
    fn read_ticket(&mut self, window: usize) -> u64;
    /// Release a received region: NR 4 `(cap, 0, 0)`.
    fn release_region(&mut self, cap: u64);
    /// Is this task's receiver-local capability still present (not revoked by the owner)?
    fn cap_live(&mut self, cap: u64) -> bool;
    /// Does the owner still have a live thread (NR 21 op 1)?
    fn alive(&mut self, owner: Owner) -> bool;
}

/// The byte span each registration's window reserves (one registration at most
/// `REG_MAX_PAGES` pages; the rest of the stride stays unmapped as a guard).
pub const REG_WINDOW_STRIDE: usize = 0x1_0000;
pub const REG_WINDOW_LEN: usize = (REG_MAX_PAGES * REG_PAGE_BYTES) as usize;
/// How many queued messages one commit will look at before giving up.
const COMMIT_PROBE_LIMIT: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Free,
    Opening {
        owner: Owner,
        ticket: u64,
        len: u64,
        direction: u32,
    },
    Bound {
        owner: Owner,
        len: u64,
        direction: u32,
        cap: u64,
    },
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    state: SlotState,
    generation: u32,
}

/// A bound registration, resolved for one transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolved {
    /// Address of the transfer's first byte in this task.
    pub addr: usize,
    pub len: usize,
}

/// Counters the witness reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RegCounters {
    pub bound: u32,
    pub unregistered: u32,
    pub auth_refused: u32,
    pub foreign_regions_released: u32,
    pub owner_released: u32,
    pub dead_owner_swept: u32,
}

pub struct RegTable<const N: usize> {
    slots: [Slot; N],
    window_base: usize,
    epoch: u64,
    ticket_state: u64,
    counters: RegCounters,
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl<const N: usize> RegTable<N> {
    /// `window_base`: the first window (page-aligned, `N * REG_WINDOW_STRIDE` bytes reserved).
    /// `epoch`: this service instance's identity, nonzero.
    pub const fn new(window_base: usize, epoch: u64) -> Self {
        Self {
            slots: [Slot {
                state: SlotState::Free,
                generation: 1,
            }; N],
            window_base,
            epoch,
            ticket_state: epoch,
            counters: RegCounters {
                bound: 0,
                unregistered: 0,
                auth_refused: 0,
                foreign_regions_released: 0,
                owner_released: 0,
                dead_owner_swept: 0,
            },
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn counters(&self) -> RegCounters {
        self.counters
    }

    pub fn bound_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|s| matches!(s.state, SlotState::Bound { .. }))
            .count()
    }

    fn window(&self, index: usize) -> usize {
        self.window_base + index * REG_WINDOW_STRIDE
    }

    fn retire(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        slot.state = SlotState::Free;
        slot.generation = slot.generation.wrapping_add(1).max(1);
    }

    /// `REG_BEGIN`: open a registration for `owner`. A previous open (not yet committed)
    /// registration of the same owner is abandoned. Returns the ticket.
    pub fn begin(&mut self, owner: Owner, direction: u32, len: u64) -> Result<u64, RegStatus> {
        if !reg_direction_ok(direction) || !reg_len_ok(len) {
            return Err(RegStatus::BadRequest);
        }
        for i in 0..N {
            if matches!(self.slots[i].state, SlotState::Opening { owner: o, .. } if o == owner) {
                self.retire(i);
            }
        }
        let Some(index) = self
            .slots
            .iter()
            .position(|s| matches!(s.state, SlotState::Free))
        else {
            return Err(RegStatus::Busy);
        };
        let mut ticket = 0;
        while ticket == 0 {
            ticket = splitmix64(&mut self.ticket_state);
        }
        self.slots[index].state = SlotState::Opening {
            owner,
            ticket,
            len,
            direction,
        };
        Ok(ticket)
    }

    /// `REG_COMMIT`: take the region off the admin endpoint and bind it if it carries `ticket`
    /// and the caller is the opener. Returns `(reg_id, generation, len)`.
    pub fn commit<O: RegOs>(
        &mut self,
        os: &mut O,
        owner: Owner,
        ticket: u64,
    ) -> Result<(u32, u32, u64), RegStatus> {
        let found = self.slots.iter().position(|s| {
            matches!(s.state, SlotState::Opening { owner: o, ticket: t, .. } if o == owner && t == ticket)
        });
        let Some(index) = found else {
            self.counters.auth_refused += 1;
            return Err(RegStatus::Auth);
        };
        let SlotState::Opening { len, direction, .. } = self.slots[index].state else {
            return Err(RegStatus::Auth);
        };
        let window = self.window(index);
        let write = direction & REG_DIR_READ_INTO != 0;
        for _ in 0..COMMIT_PROBE_LIMIT {
            match os.probe_region(window, REG_WINDOW_LEN, write) {
                Ok(Some(Probe::Region { cap, len: got })) => {
                    if got == len && os.read_ticket(window) == ticket {
                        self.slots[index].state = SlotState::Bound {
                            owner,
                            len,
                            direction,
                            cap,
                        };
                        self.counters.bound += 1;
                        return Ok((index as u32 + 1, self.slots[index].generation, len));
                    }
                    // Someone else's region (or a stale one): give it back, keep looking.
                    os.release_region(cap);
                    self.counters.foreign_regions_released += 1;
                }
                Ok(Some(Probe::Inline)) => {}
                Ok(None) => break,
                Err(()) => {
                    self.retire(index);
                    return Err(RegStatus::Io);
                }
            }
        }
        self.retire(index);
        self.counters.auth_refused += 1;
        Err(RegStatus::Auth)
    }

    fn bound_index(&self, reg_id: u32, generation: u32) -> Result<usize, RegStatus> {
        let index = (reg_id as usize)
            .checked_sub(1)
            .filter(|&i| i < N)
            .ok_or(RegStatus::UnknownRegistration)?;
        let slot = &self.slots[index];
        // NEGATIVE CONTROL `nc-no-generation`: the generation is not checked, so a request naming
        // a retired registration is served by whatever now occupies its slot.
        let generation_ok =
            cfg!(feature = "storage-transport-nc-no-generation") || slot.generation == generation;
        if !generation_ok || !matches!(slot.state, SlotState::Bound { .. }) {
            return Err(RegStatus::Stale);
        }
        Ok(index)
    }

    /// Retire a registration whose capability the owner has revoked (its mapping went with it).
    fn check_live<O: RegOs>(&mut self, os: &mut O, index: usize) -> Result<(), RegStatus> {
        let SlotState::Bound { cap, .. } = self.slots[index].state else {
            return Err(RegStatus::Stale);
        };
        if os.cap_live(cap) {
            return Ok(());
        }
        self.retire(index);
        self.counters.owner_released += 1;
        Err(RegStatus::Stale)
    }

    /// `UNREGISTER`: release the mapping and capability, advance the generation.
    pub fn unregister<O: RegOs>(
        &mut self,
        os: &mut O,
        owner: Owner,
        reg_id: u32,
        generation: u32,
    ) -> Result<(), RegStatus> {
        let index = self.bound_index(reg_id, generation)?;
        let SlotState::Bound { owner: o, cap, .. } = self.slots[index].state else {
            return Err(RegStatus::Stale);
        };
        if o != owner {
            self.counters.auth_refused += 1;
            return Err(RegStatus::Auth);
        }
        self.check_live(os, index)?;
        os.release_region(cap);
        self.retire(index);
        self.counters.unregistered += 1;
        Ok(())
    }

    /// Resolve `len` bytes at `offset` of a registration for a transfer that needs `need`
    /// (`REG_DIR_READ_INTO`: the server writes it; `REG_DIR_WRITE_FROM`: the server reads it).
    #[allow(clippy::too_many_arguments)]
    pub fn resolve<O: RegOs>(
        &mut self,
        os: &mut O,
        owner: Option<Owner>,
        reg_id: u32,
        generation: u32,
        need: u32,
        offset: u64,
        len: u64,
    ) -> Result<Resolved, RegStatus> {
        let index = self.bound_index(reg_id, generation)?;
        let SlotState::Bound {
            owner: o,
            len: reg_len,
            direction,
            ..
        } = self.slots[index].state
        else {
            return Err(RegStatus::Stale);
        };
        if owner.is_some_and(|owner| owner != o) {
            self.counters.auth_refused += 1;
            return Err(RegStatus::Auth);
        }
        if direction & need != need {
            return Err(RegStatus::WrongDirection);
        }
        let end = offset.checked_add(len).ok_or(RegStatus::OutOfRange)?;
        if len == 0 || end > reg_len {
            return Err(RegStatus::OutOfRange);
        }
        self.check_live(os, index)?;
        Ok(Resolved {
            addr: self.window(index) + offset as usize,
            len: len as usize,
        })
    }

    /// Is `(reg_id, generation)` still bound and its capability still present? A cheap re-check
    /// right before a server writes a registration it resolved earlier in the same request.
    pub fn still_live<O: RegOs>(&mut self, os: &mut O, reg_id: u32, generation: u32) -> bool {
        match self.bound_index(reg_id, generation) {
            Ok(index) => self.check_live(os, index).is_ok(),
            Err(_) => false,
        }
    }

    /// Release every registration (bound or open) whose owner has no live thread left.
    pub fn sweep_dead<O: RegOs>(&mut self, os: &mut O) -> u32 {
        let mut swept = 0;
        for index in 0..N {
            let (owner, cap) = match self.slots[index].state {
                SlotState::Free => continue,
                SlotState::Opening { owner, .. } => (owner, None),
                SlotState::Bound { owner, cap, .. } => (owner, Some(cap)),
            };
            if os.alive(owner) {
                continue;
            }
            if let Some(cap) = cap
                && os.cap_live(cap)
            {
                os.release_region(cap);
            }
            self.retire(index);
            swept += 1;
        }
        self.counters.dead_owner_swept += swept;
        swept
    }
}

/// A service instance's epoch: the monotonic clock at start, mixed with the TID-sized startup
/// identity, never zero.
pub fn instance_epoch(salt: u64) -> u64 {
    let now = yarm_user_rt::syscall::clock_gettime(yarm_user_rt::syscall::CLOCK_MONOTONIC)
        .map(|ts| ts.sec.wrapping_mul(1_000_000_000).wrapping_add(ts.nsec))
        .unwrap_or(0) as u64;
    let mut z = now ^ salt.rotate_left(32) ^ 0x5354_5231; // "STR1"
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (z ^ (z >> 31)).max(1)
}

/// The production [`RegOs`]: the admin endpoint's receive capability and the real syscalls.
pub struct SyscallRegOs {
    pub admin_recv: u64,
}

impl RegOs for SyscallRegOs {
    fn probe_region(
        &mut self,
        window: usize,
        window_len: usize,
        write: bool,
    ) -> Result<Option<Probe>, ()> {
        use yarm_user_rt::syscall::{ProbedMessage, recv_shared_region_probe};
        // SAFETY: the window is reserved for this registration and unmapped while it is open.
        match unsafe { recv_shared_region_probe(self.admin_recv, window, window_len, write) } {
            Ok(Some(ProbedMessage::Region { cap, len })) => Ok(Some(Probe::Region {
                cap,
                len: len as u64,
            })),
            Ok(Some(ProbedMessage::Inline { .. })) => Ok(Some(Probe::Inline)),
            Ok(None) => Ok(None),
            Err(_) => Err(()),
        }
    }

    fn read_ticket(&mut self, window: usize) -> u64 {
        // SAFETY: the region was just mapped at `window` (at least one page).
        unsafe { core::ptr::read_volatile(window as *const u64) }
    }

    fn release_region(&mut self, cap: u64) {
        // SAFETY: `cap` is this task's receiver-local copy; NR 4 `(cap, 0, 0)` releases its
        // mapping and the capability.
        let _ = unsafe { yarm_user_rt::syscall::release_shared_region_mapping(cap) };
    }

    fn cap_live(&mut self, cap: u64) -> bool {
        // NR 21 op 0 mutates nothing: a present non-reply capability answers `WrongObject`, an
        // empty or reused slot `InvalidCapability`.
        matches!(
            yarm_user_rt::syscall::ipc_caller_session(cap),
            Err(yarm_user_rt::syscall::SyscallError::WrongObject)
        )
    }

    fn alive(&mut self, owner: Owner) -> bool {
        // A refusal (not a SystemServer, or a transient error) counts as alive: never release a
        // registration on a guess.
        yarm_user_rt::syscall::ipc_session_live_threads(owner.tgid, owner.incarnation)
            .map(|n| n != 0)
            .unwrap_or(true)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    extern crate std;
    use super::*;
    use std::vec;
    use yarm_ipc_abi::regio_abi::{REG_DIR_BOTH, REG_DIR_WRITE_FROM};

    /// A scripted admin endpoint and capability space.
    #[derive(Default)]
    pub(crate) struct FakeOs {
        /// Queued messages: `Some((cap, len, ticket))` is a region, `None` an inline message.
        pub queue: std::collections::VecDeque<Option<(u64, u64, u64)>>,
        pub mapped: std::collections::BTreeMap<usize, (u64, u64)>,
        pub live_caps: std::collections::BTreeSet<u64>,
        pub released: std::vec::Vec<u64>,
        pub dead: std::vec::Vec<Owner>,
        pub probe_error: bool,
    }

    impl FakeOs {
        pub(crate) fn queue_region(&mut self, cap: u64, len: u64, ticket: u64) {
            self.queue.push_back(Some((cap, len, ticket)));
        }
    }

    impl RegOs for FakeOs {
        fn probe_region(
            &mut self,
            window: usize,
            window_len: usize,
            _write: bool,
        ) -> Result<Option<Probe>, ()> {
            if self.probe_error {
                return Err(());
            }
            match self.queue.pop_front() {
                None => Ok(None),
                Some(None) => Ok(Some(Probe::Inline)),
                Some(Some((cap, len, ticket))) => {
                    assert!(len as usize <= window_len);
                    self.mapped.insert(window, (cap, ticket));
                    self.live_caps.insert(cap);
                    Ok(Some(Probe::Region { cap, len }))
                }
            }
        }
        fn read_ticket(&mut self, window: usize) -> u64 {
            self.mapped.get(&window).map(|m| m.1).unwrap_or(0)
        }
        fn release_region(&mut self, cap: u64) {
            assert!(self.live_caps.remove(&cap), "release of a dead cap {cap}");
            self.mapped.retain(|_, m| m.0 != cap);
            self.released.push(cap);
        }
        fn cap_live(&mut self, cap: u64) -> bool {
            self.live_caps.contains(&cap)
        }
        fn alive(&mut self, owner: Owner) -> bool {
            !self.dead.contains(&owner)
        }
    }

    pub(crate) const A: Owner = Owner {
        tgid: 10,
        incarnation: 1,
    };
    const B: Owner = Owner {
        tgid: 11,
        incarnation: 1,
    };

    fn bound(t: &mut RegTable<2>, os: &mut FakeOs, owner: Owner, dir: u32, cap: u64) -> (u32, u32) {
        let ticket = t.begin(owner, dir, 8192).expect("begin");
        os.queue_region(cap, 8192, ticket);
        let (id, generation, len) = t.commit(os, owner, ticket).expect("commit");
        assert_eq!(len, 8192);
        (id, generation)
    }

    #[test]
    fn begin_commit_binds_owner_direction_range_and_generation() {
        let mut t = RegTable::<2>::new(0x3200_0000, 0xE);
        let mut os = FakeOs::default();
        let (id, g) = bound(&mut t, &mut os, A, REG_DIR_READ_INTO, 100);
        let r = t
            .resolve(&mut os, Some(A), id, g, REG_DIR_READ_INTO, 512, 4096)
            .unwrap();
        assert_eq!(r.addr, 0x3200_0000 + 512);
        assert_eq!(
            t.resolve(&mut os, Some(A), id, g, REG_DIR_WRITE_FROM, 0, 512),
            Err(RegStatus::WrongDirection)
        );
        assert_eq!(
            t.resolve(&mut os, Some(A), id, g, REG_DIR_READ_INTO, 4096, 4097),
            Err(RegStatus::OutOfRange)
        );
        assert_eq!(
            t.resolve(&mut os, Some(B), id, g, REG_DIR_READ_INTO, 0, 512),
            Err(RegStatus::Auth)
        );
        assert_eq!(
            t.resolve(&mut os, Some(A), id, g + 1, REG_DIR_READ_INTO, 0, 512),
            Err(RegStatus::Stale)
        );
        assert_eq!(
            t.resolve(&mut os, Some(A), 3, g, REG_DIR_READ_INTO, 0, 512),
            Err(RegStatus::UnknownRegistration)
        );
    }

    #[test]
    fn a_region_without_the_ticket_is_released_and_never_bound() {
        let mut t = RegTable::<2>::new(0x3200_0000, 0xE);
        let mut os = FakeOs::default();
        let ticket = t.begin(A, REG_DIR_BOTH, 8192).unwrap();
        // A forged region (wrong ticket), an inline message, then the owner's region.
        os.queue_region(7, 8192, ticket ^ 1);
        os.queue.push_back(None);
        os.queue_region(8, 8192, ticket);
        let (id, g, _) = t.commit(&mut os, A, ticket).unwrap();
        assert_eq!(os.released, vec![7]);
        assert!(
            t.resolve(&mut os, Some(A), id, g, REG_DIR_BOTH, 0, 512)
                .is_ok()
        );
        // Another caller cannot commit A's ticket; a wrong ticket is refused without probing.
        let t2 = t.begin(A, REG_DIR_BOTH, 4096).unwrap();
        assert_eq!(t.commit(&mut os, B, t2), Err(RegStatus::Auth));
        assert_eq!(t.commit(&mut os, A, t2 ^ 5), Err(RegStatus::Auth));
        // Nothing queued: the open registration is abandoned.
        assert_eq!(t.commit(&mut os, A, t2), Err(RegStatus::Auth));
        assert_eq!(t.commit(&mut os, A, t2), Err(RegStatus::Auth));
    }

    #[test]
    fn a_length_mismatch_is_not_bound() {
        let mut t = RegTable::<2>::new(0x3200_0000, 0xE);
        let mut os = FakeOs::default();
        let ticket = t.begin(A, REG_DIR_BOTH, 8192).unwrap();
        os.queue_region(9, 4096, ticket);
        assert_eq!(t.commit(&mut os, A, ticket), Err(RegStatus::Auth));
        assert_eq!(os.released, vec![9]);
        assert_eq!(t.bound_count(), 0);
    }

    #[test]
    fn unregister_releases_and_makes_the_old_generation_stale() {
        let mut t = RegTable::<2>::new(0x3200_0000, 0xE);
        let mut os = FakeOs::default();
        let (id, g) = bound(&mut t, &mut os, A, REG_DIR_BOTH, 21);
        assert_eq!(t.unregister(&mut os, B, id, g), Err(RegStatus::Auth));
        assert_eq!(t.unregister(&mut os, A, id, g), Ok(()));
        assert_eq!(os.released, vec![21]);
        assert_eq!(
            t.resolve(&mut os, Some(A), id, g, REG_DIR_BOTH, 0, 512),
            Err(RegStatus::Stale)
        );
        assert_eq!(t.unregister(&mut os, A, id, g), Err(RegStatus::Stale));
        // The slot is reused with a new generation; the old one stays stale.
        let (id2, g2) = bound(&mut t, &mut os, A, REG_DIR_BOTH, 22);
        assert_eq!(id2, id);
        assert_ne!(g2, g);
        assert_eq!(
            t.resolve(&mut os, Some(A), id, g, REG_DIR_BOTH, 0, 512),
            Err(RegStatus::Stale)
        );
    }

    #[test]
    fn an_owner_revoke_retires_the_registration_without_touching_it() {
        let mut t = RegTable::<2>::new(0x3200_0000, 0xE);
        let mut os = FakeOs::default();
        let (id, g) = bound(&mut t, &mut os, A, REG_DIR_BOTH, 31);
        os.live_caps.remove(&31); // the owner's NR 4 explicit release revoked our copy
        assert_eq!(
            t.resolve(&mut os, Some(A), id, g, REG_DIR_BOTH, 0, 512),
            Err(RegStatus::Stale)
        );
        assert!(os.released.is_empty());
        assert_eq!(t.counters().owner_released, 1);
        assert_eq!(t.bound_count(), 0);
    }

    #[test]
    fn a_dead_owner_is_swept_and_its_mapping_released() {
        let mut t = RegTable::<2>::new(0x3200_0000, 0xE);
        let mut os = FakeOs::default();
        let (_id, _g) = bound(&mut t, &mut os, A, REG_DIR_BOTH, 41);
        let (_idb, _gb) = bound(&mut t, &mut os, B, REG_DIR_BOTH, 42);
        assert_eq!(t.sweep_dead(&mut os), 0);
        os.dead.push(A);
        assert_eq!(t.sweep_dead(&mut os), 1);
        assert_eq!(os.released, vec![41]);
        assert_eq!(t.bound_count(), 1);
    }

    #[test]
    fn the_table_is_bounded_and_refuses_bad_shapes() {
        let mut t = RegTable::<2>::new(0x3200_0000, 0xE);
        let mut os = FakeOs::default();
        assert_eq!(t.begin(A, 0, 4096), Err(RegStatus::BadRequest));
        assert_eq!(t.begin(A, REG_DIR_BOTH, 4095), Err(RegStatus::BadRequest));
        bound(&mut t, &mut os, A, REG_DIR_BOTH, 51);
        bound(&mut t, &mut os, B, REG_DIR_BOTH, 52);
        assert_eq!(t.begin(A, REG_DIR_BOTH, 4096), Err(RegStatus::Busy));
    }

    #[test]
    fn tickets_are_single_use_nonzero_and_distinct() {
        let mut t = RegTable::<2>::new(0x3200_0000, 0xE);
        let a = t.begin(A, REG_DIR_BOTH, 4096).unwrap();
        let b = t.begin(A, REG_DIR_BOTH, 4096).unwrap(); // abandons the first open
        assert!(a != 0 && b != 0 && a != b);
        let mut os = FakeOs::default();
        os.queue_region(61, 4096, a);
        assert_eq!(t.commit(&mut os, A, a), Err(RegStatus::Auth));
    }
}
