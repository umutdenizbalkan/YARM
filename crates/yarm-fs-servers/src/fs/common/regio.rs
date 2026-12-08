// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! STORAGE-TRANSPORT1 — the server side of a registered buffer, shared by blkcache (client
//! buffers), the block service (blkcache's staging buffer) and, since VFS-SESSION1, ramfs (a
//! delegated file session's registered windows). Wire records: `regio_abi`. It lives here, in the
//! fs servers, so ramfs can use it; `yarm_driver_servers::drivers::regio` re-exports it unchanged.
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
        let generation_ok = cfg!(feature = "storage-transport-nc-no-generation")
            || cfg!(feature = "vfs-session-nc-no-generation")
            || slot.generation == generation;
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
        self.resolve_with(os, owner, reg_id, generation, need, offset, len, true)
    }

    /// [`RegTable::resolve`], with the capability liveness check (`check_live`, one NR 21) made
    /// only when `check_live` is set. VFS-RING1: a ring pass checks each registration it uses
    /// once, then resolves the pass's other entries on it without a syscall each.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_with<O: RegOs>(
        &mut self,
        os: &mut O,
        owner: Option<Owner>,
        reg_id: u32,
        generation: u32,
        need: u32,
        offset: u64,
        len: u64,
        check_live: bool,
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
        if check_live {
            self.check_live(os, index)?;
        }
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

    /// Release every registration (bound or open) of `owner` (VFS-SESSION1: a session server
    /// whose owner's last session ended — it cannot ask the kernel whether the owner lives, NR 21
    /// op 1 being the SystemServer's). Returns how many were released.
    pub fn release_owner<O: RegOs>(&mut self, os: &mut O, owner: Owner) -> u32 {
        let mut released = 0;
        for index in 0..N {
            let cap = match self.slots[index].state {
                SlotState::Opening { owner: o, .. } if o == owner => None,
                SlotState::Bound { owner: o, cap, .. } if o == owner => Some(cap),
                _ => continue,
            };
            if let Some(cap) = cap
                && os.cap_live(cap)
            {
                os.release_region(cap);
            }
            self.retire(index);
            released += 1;
        }
        self.counters.owner_released += released;
        released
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
