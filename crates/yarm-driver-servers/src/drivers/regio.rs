// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! STORAGE-TRANSPORT1 — the server side of a registered buffer. VFS-SESSION1 moved the table to
//! `yarm_fs_servers::common::regio` (ramfs uses it too); this module re-exports it unchanged, and
//! keeps its tests (blkcache's and the block service's tests use their fake OS).

pub use yarm_fs_servers::common::regio::*;
#[cfg(test)]
use yarm_ipc_abi::regio_abi::{REG_DIR_READ_INTO, RegStatus};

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
