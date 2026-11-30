// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! STORAGE-TRANSPORT1 — hosted production-path tests of the client → blkcache → block service
//! transport. The blkcache core (`cache.rs`), both registration tables (`regio.rs`) and the block
//! service's handlers (`virtio_blk::service`) over the production memory device are the code under
//! test; only the kernel is simulated: endpoints (a reply queue with scripted delay, refusal and
//! failure), MemoryObjects (byte vectors), mappings and capability revocation.

extern crate std;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

use yarm_ipc_abi::block_abi::*;
use yarm_ipc_abi::block_backend_abi::{
    BLK_BACKEND_OP_QUERY_STATE, BLK_BACKEND_STATUS_EAGAIN, BlkBackendQueryRequest,
    BlkBackendResponse,
};
use yarm_ipc_abi::regio_abi::*;

use super::cache::*;
use crate::drivers::regio::{Owner, Probe, REG_WINDOW_STRIDE, RegOs, RegTable};
use crate::drivers::virtio_blk::backend::virtio::VirtioBlkMemoryDevice;
use crate::drivers::virtio_blk::service::{
    BlockWriteService, STAGING_REGISTRATIONS, STAGING_WINDOW_BASE, WindowMem,
};

type Objects = Rc<RefCell<Vec<Vec<u8>>>>;

const CLIENT: Owner = Owner {
    tgid: 1,
    incarnation: 1,
};
const CACHE_OWNER: Owner = Owner {
    tgid: 8,
    incarnation: 1,
};

// ── the simulated block service ─────────────────────────────────────────────────────────────

struct BackendOs {
    objects: Objects,
    admin_queue: VecDeque<(u64, usize, u64)>,
    /// window base → object
    maps: BTreeMap<usize, usize>,
    /// cap → object
    live: BTreeMap<u64, usize>,
}

impl RegOs for BackendOs {
    fn probe_region(&mut self, window: usize, _len: usize, _w: bool) -> Result<Option<Probe>, ()> {
        Ok(self.admin_queue.pop_front().map(|(cap, obj, len)| {
            self.maps.insert(window, obj);
            self.live.insert(cap, obj);
            Probe::Region { cap, len }
        }))
    }
    fn read_ticket(&mut self, window: usize) -> u64 {
        let obj = self.maps[&window];
        u64::from_le_bytes(self.objects.borrow()[obj][..8].try_into().unwrap())
    }
    fn release_region(&mut self, cap: u64) {
        if let Some(obj) = self.live.remove(&cap) {
            self.maps.retain(|_, o| *o != obj);
        }
    }
    fn cap_live(&mut self, cap: u64) -> bool {
        self.live.contains_key(&cap)
    }
    fn alive(&mut self, _owner: Owner) -> bool {
        true
    }
}

struct BackendMem {
    objects: Objects,
    maps: BTreeMap<usize, usize>,
}

impl BackendMem {
    fn locate(&self, addr: usize) -> (usize, usize) {
        let (&base, &obj) = self.maps.range(..=addr).next_back().expect("mapped");
        (obj, addr - base)
    }
}

impl WindowMem for BackendMem {
    fn read(&mut self, addr: usize, out: &mut [u8]) {
        let (obj, o) = self.locate(addr);
        out.copy_from_slice(&self.objects.borrow()[obj][o..o + out.len()]);
    }
    fn write(&mut self, addr: usize, data: &[u8]) {
        let (obj, o) = self.locate(addr);
        self.objects.borrow_mut()[obj][o..o + data.len()].copy_from_slice(data);
    }
}

struct Backend {
    send_cap: u64,
    admin_cap: u64,
    svc: BlockWriteService<VirtioBlkMemoryDevice<32>>,
    table: RegTable<STAGING_REGISTRATIONS>,
    os: BackendOs,
}

impl Backend {
    fn new(objects: &Objects, send_cap: u64, admin_cap: u64, epoch: u64) -> Self {
        let mut device = VirtioBlkMemoryDevice::<32>::new();
        for lba in 0..32u64 {
            let sector: [u8; 512] =
                core::array::from_fn(|i| (lba as u8).wrapping_mul(29) ^ (i as u8) ^ (epoch as u8));
            device.write_sector(lba, &sector).unwrap();
        }
        Self {
            send_cap,
            admin_cap,
            svc: BlockWriteService::with_epoch(device, epoch),
            table: RegTable::new(STAGING_WINDOW_BASE, epoch),
            os: BackendOs {
                objects: objects.clone(),
                admin_queue: VecDeque::new(),
                maps: BTreeMap::new(),
                live: BTreeMap::new(),
            },
        }
    }

    fn sector(&mut self, lba: u64) -> [u8; 512] {
        self.svc.read_sector(lba).unwrap()
    }

    /// The block service's dispatch for one request (the run loop's arms, over the same
    /// handlers). The caller is always blkcache.
    fn serve(&mut self, opcode: u16, payload: &[u8]) -> Vec<u8> {
        let epoch = self.svc.epoch();
        match opcode {
            BLK_OP_GET_INFO => self.svc.handle_get_info(payload).encode().to_vec(),
            BLK_OP_READ => {
                let r = BlkReadRequest::decode(payload).unwrap();
                let (b, n) = self.svc.handle_read(&r).encode();
                b[..n].to_vec()
            }
            BLK_OP_WRITE => self
                .svc
                .handle_write(&BlkWriteRequest::decode(payload).unwrap())
                .encode()
                .to_vec(),
            BLK_OP_REG_BEGIN => {
                let r = RegBeginRequest::decode(payload).unwrap();
                let res = self.table.begin(CACHE_OWNER, r.direction, r.len);
                RegBeginReply {
                    request_id: r.request_id,
                    status: res.err().unwrap_or(RegStatus::Ok) as u32,
                    ticket: res.unwrap_or(0),
                }
                .encode()
                .to_vec()
            }
            BLK_OP_REG_COMMIT => {
                let r = RegCommitRequest::decode(payload).unwrap();
                let mut reply = RegReply {
                    request_id: r.request_id,
                    status: 0,
                    reg_id: 0,
                    generation: 0,
                    bytes: 0,
                    epoch,
                };
                match self.table.commit(&mut self.os, CACHE_OWNER, r.ticket) {
                    Ok((id, g, len)) => {
                        reply.reg_id = id;
                        reply.generation = g;
                        reply.bytes = len;
                    }
                    Err(s) => reply.status = s as u32,
                }
                reply.encode().to_vec()
            }
            BLK_OP_READ_REG | BLK_OP_WRITE_REG => {
                let r = RegIoRequest::decode(payload).unwrap();
                let mut mem = BackendMem {
                    objects: self.os.objects.clone(),
                    maps: self.os.maps.clone(),
                };
                self.svc
                    .handle_reg_io(
                        &mut self.table,
                        &mut self.os,
                        &mut mem,
                        Some(CACHE_OWNER),
                        opcode == BLK_OP_READ_REG,
                        &r,
                    )
                    .encode()
                    .to_vec()
            }
            BLK_BACKEND_OP_QUERY_STATE => {
                let r = BlkBackendQueryRequest::decode(payload).unwrap();
                BlkBackendResponse {
                    req_id: r.req_id,
                    status: BLK_BACKEND_STATUS_EAGAIN,
                    actual_bytes: 0,
                    backend_generation: epoch,
                    logical_block_size: 512,
                    physical_block_size: 512,
                }
                .encode()
                .to_vec()
            }
            _ => vec![],
        }
    }
}

// ── the simulated kernel, seen from blkcache ────────────────────────────────────────────────

#[derive(Default)]
struct Knobs {
    /// Hold the next request (and everything queued behind it) for this many receives.
    delay_next: Option<usize>,
    /// The next send is refused as `QueueFull` / fails.
    queue_full_next: bool,
    fail_next_send: bool,
    /// Staging allocation fails.
    alloc_fails: bool,
    /// Held requests are still processed (their staging access happens) but their replies are
    /// refused, as this kernel refuses the NR 7 of a request whose caller's deadline expired.
    drop_held_replies: bool,
}

struct World {
    objects: Objects,
    backends: Vec<Backend>,
    /// blkcache's mappings: va → (object, len)
    maps: BTreeMap<usize, (usize, usize)>,
    /// blkcache's capabilities: cap → object (client regions it received, its staging object)
    caps: BTreeMap<u64, usize>,
    /// Objects whose owner revoked every copy.
    revoked: BTreeSet<usize>,
    client_admin: VecDeque<(u64, usize, u64)>,
    replies: VecDeque<Reply>,
    held: VecDeque<(u64, u16, Vec<u8>)>,
    held_until: usize,
    recvs: usize,
    sends: usize,
    now: u64,
    next_cap: u64,
    dead: Vec<Owner>,
    knobs: Knobs,
    notes: Vec<Event>,
    refused_replies: usize,
}

impl World {
    fn new() -> Self {
        let objects: Objects = Rc::new(RefCell::new(Vec::new()));
        let backend = Backend::new(&objects, 900, 901, 0xB1);
        Self {
            objects,
            backends: vec![backend],
            maps: BTreeMap::new(),
            caps: BTreeMap::new(),
            revoked: BTreeSet::new(),
            client_admin: VecDeque::new(),
            replies: VecDeque::new(),
            held: VecDeque::new(),
            held_until: 0,
            recvs: 0,
            sends: 0,
            now: 1_000,
            next_cap: 1,
            dead: Vec::new(),
            knobs: Knobs::default(),
            notes: Vec::new(),
            refused_replies: 0,
        }
    }

    fn new_object(&mut self, len: usize, fill: u8) -> usize {
        let mut objs = self.objects.borrow_mut();
        objs.push(vec![fill; len]);
        objs.len() - 1
    }

    fn cap(&mut self) -> u64 {
        self.next_cap += 1;
        self.next_cap
    }

    fn locate(&self, va: usize) -> (usize, usize) {
        let (&base, &(obj, len)) = self
            .maps
            .range(..=va)
            .next_back()
            .expect("blkcache mapping");
        assert!(
            va < base + len,
            "access outside blkcache's mappings: {va:#x}"
        );
        assert!(
            !self.revoked.contains(&obj),
            "blkcache touched a revoked object"
        );
        (obj, va - base)
    }

    fn backend(&mut self, send_cap: u64) -> Option<&mut Backend> {
        self.backends.iter_mut().find(|b| b.send_cap == send_cap)
    }

    fn deliver(&mut self, send_cap: u64, opcode: u16, payload: &[u8]) {
        if let Some(b) = self.backend(send_cap) {
            let out = b.serve(opcode, payload);
            if !out.is_empty() {
                self.replies.push_back(Reply::from_slice(&out));
            }
        }
    }

    fn release_due(&mut self) {
        if self.recvs >= self.held_until {
            // Only the request that was being held when the knob was set (the first released)
            // has its reply refused; requests queued behind it are answered normally.
            let mut drop = core::mem::take(&mut self.knobs.drop_held_replies);
            while let Some((cap, op, payload)) = self.held.pop_front() {
                let before = self.replies.len();
                self.deliver(cap, op, &payload);
                if core::mem::take(&mut drop) {
                    self.replies.truncate(before);
                    self.refused_replies += 1;
                }
            }
        }
    }

    /// A client's buffer, registered with blkcache through the production table.
    fn register_client(
        &mut self,
        cache: &mut Cache,
        owner: Owner,
        dir: u32,
        pages: usize,
    ) -> (u32, u32, usize) {
        let len = pages * 4096;
        let ticket = cache.clients.begin(owner, dir, len as u64).unwrap();
        let obj = self.new_object(len, 0);
        self.objects.borrow_mut()[obj][..8].copy_from_slice(&ticket.to_le_bytes());
        let cap = self.cap();
        self.client_admin.push_back((cap, obj, len as u64));
        let (id, g, got) = cache.clients.commit(self, owner, ticket).unwrap();
        assert_eq!(got, len as u64);
        (id, g, obj)
    }

    fn client_bytes(&self, obj: usize) -> Vec<u8> {
        self.objects.borrow()[obj].clone()
    }

    fn fill_client(&mut self, obj: usize, f: impl Fn(usize) -> u8) {
        for (i, b) in self.objects.borrow_mut()[obj].iter_mut().enumerate() {
            *b = f(i);
        }
    }
}

impl RegOs for World {
    fn probe_region(
        &mut self,
        window: usize,
        window_len: usize,
        _w: bool,
    ) -> Result<Option<Probe>, ()> {
        Ok(self.client_admin.pop_front().map(|(cap, obj, len)| {
            assert!(len as usize <= window_len);
            self.maps.insert(window, (obj, len as usize));
            self.caps.insert(cap, obj);
            Probe::Region { cap, len }
        }))
    }
    fn read_ticket(&mut self, window: usize) -> u64 {
        let (obj, o) = self.locate(window);
        u64::from_le_bytes(self.objects.borrow()[obj][o..o + 8].try_into().unwrap())
    }
    fn release_region(&mut self, cap: u64) {
        let obj = self.caps.remove(&cap).expect("release of a live cap");
        self.maps.retain(|_, (o, _)| *o != obj);
    }
    fn cap_live(&mut self, cap: u64) -> bool {
        self.caps
            .get(&cap)
            .is_some_and(|obj| !self.revoked.contains(obj))
    }
    fn alive(&mut self, owner: Owner) -> bool {
        !self.dead.contains(&owner)
    }
}

impl CacheOs for World {
    fn send(&mut self, send_cap: u64, opcode: u16, payload: &[u8]) -> Result<(), SendError> {
        if core::mem::take(&mut self.knobs.queue_full_next) {
            return Err(SendError::QueueFull);
        }
        if core::mem::take(&mut self.knobs.fail_next_send) {
            return Err(SendError::Failed);
        }
        self.sends += 1;
        if let Some(n) = self.knobs.delay_next.take() {
            self.held_until = self.recvs + n;
            self.held.push_back((send_cap, opcode, payload.to_vec()));
        } else if self.held.iter().any(|(cap, _, _)| *cap == send_cap) {
            // That block service is single-threaded: this waits behind its held request.
            self.held.push_back((send_cap, opcode, payload.to_vec()));
        } else {
            self.deliver(send_cap, opcode, payload);
        }
        Ok(())
    }
    fn recv_until(&mut self, deadline_ns: Option<u64>) -> Result<Option<Reply>, ()> {
        self.recvs += 1;
        self.release_due();
        match self.replies.pop_front() {
            Some(r) => Ok(Some(r)),
            None => {
                if let Some(d) = deadline_ns {
                    self.now = self.now.max(d);
                }
                Ok(None)
            }
        }
    }
    fn now_ns(&mut self) -> u64 {
        self.now
    }
    fn alloc_staging(&mut self, va: usize, len: u64) -> Result<u64, ()> {
        if self.knobs.alloc_fails {
            return Err(());
        }
        assert!(!self.maps.contains_key(&va), "staging range already mapped");
        let obj = self.new_object(len as usize, 0);
        self.maps.insert(va, (obj, len as usize));
        let cap = self.cap();
        self.caps.insert(cap, obj);
        Ok(cap)
    }
    fn release_staging(&mut self, cap: u64, va: usize, _len: u64) {
        let obj = self.caps.remove(&cap).expect("staging cap");
        self.maps.remove(&va);
        // NR 4 explicit: every copy is revoked, with its mapping.
        for b in self.backends.iter_mut() {
            b.os.live.retain(|_, o| *o != obj);
            b.os.maps.retain(|_, o| *o != obj);
        }
        self.revoked.insert(obj);
    }
    fn send_region(&mut self, admin_send: u64, cap: u64, len: u64) -> Result<(), ()> {
        let obj = self.caps[&cap];
        let copy = self.cap();
        let b = self
            .backends
            .iter_mut()
            .find(|b| b.admin_cap == admin_send)
            .ok_or(())?;
        b.os.admin_queue.push_back((copy, obj, len));
        Ok(())
    }
    fn copy(&mut self, dst: usize, src: usize, len: usize) {
        let (so, s) = self.locate(src);
        let (dobj, d) = self.locate(dst);
        let data = self.objects.borrow()[so][s..s + len].to_vec();
        self.objects.borrow_mut()[dobj][d..d + len].copy_from_slice(&data);
    }
    fn write_bytes(&mut self, dst: usize, data: &[u8]) {
        let (o, d) = self.locate(dst);
        self.objects.borrow_mut()[o][d..d + data.len()].copy_from_slice(data);
    }
    fn read_bytes(&mut self, src: usize, out: &mut [u8]) {
        let (o, s) = self.locate(src);
        out.copy_from_slice(&self.objects.borrow()[o][s..s + out.len()]);
    }
    fn note(&mut self, event: Event) {
        self.notes.push(event);
    }
}

// ── fixtures ────────────────────────────────────────────────────────────────────────────────

fn cache_with_backend(w: &mut World) -> Cache {
    let mut cache = Cache::new(0xCA);
    register_backend(&mut cache.backends, 1, 900, 512, 32).unwrap();
    cache.set_backend_admin(1, 901).unwrap();
    let _ = w;
    cache
}

fn io(reg: (u32, u32), sectors: u32, lba: u64, buf_offset: u64) -> RegIoRequest {
    RegIoRequest {
        request_id: 70,
        reg_id: reg.0,
        generation: reg.1,
        sectors,
        lba,
        buf_offset,
        device_id: 1,
        flags: 0,
        delay_ms: 0,
    }
}

fn ok(r: RegReply) -> u64 {
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::Ok), "{r:?}");
    r.bytes
}

const GUARD: u8 = 0xA5;

// ── the data path ───────────────────────────────────────────────────────────────────────────

/// Single, multi and maximum-size registered reads at a nonzero LBA into a nonzero buffer
/// offset: the bytes are the device's, and the guards on both sides are untouched.
#[test]
fn registered_reads_of_one_three_and_eight_sectors_are_exact_and_guarded() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, obj) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 2);
    for (sectors, lba, off) in [(1u32, 5u64, 512u64), (3, 11, 1024), (8, 17, 1536)] {
        w.fill_client(obj, |_| GUARD);
        let n = ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), sectors, lba, off)));
        assert_eq!(n, u64::from(sectors) * 512);
        let buf = w.client_bytes(obj);
        let end = (off + n) as usize;
        assert!(
            buf[..off as usize].iter().all(|&b| b == GUARD),
            "front guard"
        );
        assert!(buf[end..].iter().all(|&b| b == GUARD), "back guard");
        for i in 0..sectors as u64 {
            let o = (off + i * 512) as usize;
            assert_eq!(
                &buf[o..o + 512],
                &w.backends[0].sector(lba + i)[..],
                "lba {}",
                lba + i
            );
        }
    }
    assert!(
        w.notes
            .iter()
            .any(|e| matches!(e, Event::StagingReady { epoch: 0xB1, .. }))
    );
}

/// Registered writes land on the DEVICE (read back from the block service directly, not
/// through blkcache), only on the named sectors, and are never answered from blkcache's cache.
#[test]
fn registered_writes_reach_the_device_exactly_and_nowhere_else() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, obj) = w.register_client(&mut cache, CLIENT, REG_DIR_WRITE_FROM, 3);
    for (sectors, lba, off) in [(1u32, 2u64, 512u64), (4, 9, 4096), (8, 20, 4608)] {
        let before: Vec<[u8; 512]> = (0..32).map(|l| w.backends[0].sector(l)).collect();
        w.fill_client(obj, |i| (i as u8).wrapping_mul(7) ^ (lba as u8));
        ok(cache.reg_io(&mut w, CLIENT, false, &io((id, g), sectors, lba, off)));
        let buf = w.client_bytes(obj);
        for l in 0..32u64 {
            let now = w.backends[0].sector(l);
            if (lba..lba + u64::from(sectors)).contains(&l) {
                let o = (off + (l - lba) * 512) as usize;
                assert_eq!(&now[..], &buf[o..o + 512], "lba {l}");
            } else {
                assert_eq!(now, before[l as usize], "lba {l} must not change");
            }
        }
        // blkcache keeps no copy of a registered write that could echo it back.
        for l in lba..lba + u64::from(sectors) {
            assert_eq!(cache.write_cache.read_sector(1, l), None);
        }
    }
}

/// A registered read after a registered write returns the device's bytes (read back through
/// the whole path into a second buffer).
#[test]
fn a_write_then_a_read_through_the_path_round_trips() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (wid, wg, wobj) = w.register_client(&mut cache, CLIENT, REG_DIR_WRITE_FROM, 1);
    let (rid, rg, robj) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    w.fill_client(wobj, |i| (i * 13 + 1) as u8);
    ok(cache.reg_io(&mut w, CLIENT, false, &io((wid, wg), 8, 24, 0)));
    w.fill_client(robj, |_| 0);
    ok(cache.reg_io(&mut w, CLIENT, true, &io((rid, rg), 8, 24, 0)));
    assert_eq!(w.client_bytes(robj), w.client_bytes(wobj));
}

// ── refusals ────────────────────────────────────────────────────────────────────────────────

#[test]
fn wrong_direction_out_of_range_and_bad_shapes_are_refused_before_any_backend_traffic() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, _) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    let cases = [
        (false, io((id, g), 1, 0, 0), RegStatus::WrongDirection),
        (true, io((id, g), 1, 32, 0), RegStatus::OutOfRange),
        (true, io((id, g), 8, 25, 0), RegStatus::OutOfRange),
        (true, io((id, g), 9, 0, 0), RegStatus::OutOfRange),
        (true, io((id, g), 0, 0, 0), RegStatus::OutOfRange),
        (true, io((id, g), 2, 0, 3584), RegStatus::OutOfRange),
        (true, io((id, g), 1, u64::MAX, 0), RegStatus::OutOfRange),
        (
            true,
            RegIoRequest {
                device_id: 7,
                ..io((id, g), 1, 0, 0)
            },
            RegStatus::Unavailable,
        ),
        (
            true,
            RegIoRequest {
                flags: 1 << 9,
                ..io((id, g), 1, 0, 0)
            },
            RegStatus::BadRequest,
        ),
    ];
    for (read, req, want) in cases {
        let r = cache.reg_io(&mut w, CLIENT, read, &req);
        assert_eq!(RegStatus::from_u32(r.status), Some(want), "{req:?}");
    }
    assert_eq!(w.sends, 0, "no refusal may reach the backend");
}

#[test]
fn another_process_cannot_use_or_unregister_a_registration() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, _) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    let other = Owner {
        tgid: 44,
        incarnation: 1,
    };
    let r = cache.reg_io(&mut w, other, true, &io((id, g), 1, 0, 0));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::Auth));
    assert_eq!(
        cache.clients.unregister(&mut w, other, id, g),
        Err(RegStatus::Auth)
    );
    // A new incarnation of the same thread group is another process.
    let reborn = Owner {
        incarnation: 2,
        ..CLIENT
    };
    let r = cache.reg_io(&mut w, reborn, true, &io((id, g), 1, 0, 0));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::Auth));
}

/// Unregister, then a new registration that reuses the slot: the old `(reg_id, generation)`
/// is stale and never reaches the new buffer.
#[test]
fn a_stale_registration_is_refused_after_unregister_and_after_slot_reuse() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, _) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    cache.clients.unregister(&mut w, CLIENT, id, g).unwrap();
    let r = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 0, 0));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::Stale));
    let (id2, g2, obj2) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    assert_eq!(id2, id);
    assert_ne!(g2, g);
    w.fill_client(obj2, |_| GUARD);
    let r = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 0, 0));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::Stale));
    assert!(w.client_bytes(obj2).iter().all(|&b| b == GUARD));
}

/// The owner's own release (NR 4 explicit) revokes blkcache's copy: the registration retires,
/// blkcache never touches the object again.
#[test]
fn an_owner_release_without_unregister_retires_the_registration() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, obj) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    w.revoked.insert(obj);
    w.maps.retain(|_, (o, _)| *o != obj);
    let r = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 0, 0));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::Stale));
    assert_eq!(cache.clients.bound_count(), 0);
}

/// An owner that exits holding a registration is swept on the next request: blkcache releases
/// its mapping (the object is reclaimed once the owner is reaped).
#[test]
fn a_dead_owners_registration_is_swept_and_released() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let child = Owner {
        tgid: 30,
        incarnation: 1,
    };
    let (_id, _g, obj) = w.register_client(&mut cache, child, REG_DIR_READ_INTO, 1);
    let (id, g, _) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    w.dead.push(child);
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 3, 0)));
    assert!(
        !w.caps.values().any(|&o| o == obj),
        "the dead owner's copy is released"
    );
    assert_eq!(cache.clients.bound_count(), 1);
    assert!(w.notes.contains(&Event::OwnersSwept { count: 1 }));
}

// ── F11: correlation, delay, full queue, failed send ────────────────────────────────────────

/// F11 reproduced against the bae150be shape and repaired: a reply that arrives after the
/// deadline is a TIMED_OUT answer for ITS request, and the next request is answered by its own
/// reply — the late one is recognised (its staging slot leaves quarantine) and discarded, and its
/// data never reaches any client buffer.
#[test]
fn a_late_reply_cannot_complete_the_next_request() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, obj) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    // Warm (staging set up) so the delayed request is the data request itself.
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 1, 0)));
    w.fill_client(obj, |_| GUARD);
    w.knobs.delay_next = Some(2);
    let a = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 8, 4, 0));
    assert_eq!(RegStatus::from_u32(a.status), Some(RegStatus::TimedOut));
    assert!(
        w.client_bytes(obj).iter().all(|&b| b == GUARD),
        "a timed-out read writes nothing"
    );
    assert_eq!(cache.quarantined_slots(), 1);
    // B: a different LBA. Its exchange sees A's late reply first.
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 21, 0)));
    let buf = w.client_bytes(obj);
    assert_eq!(
        &buf[..512],
        &w.backends[0].sector(21)[..],
        "B got B's sector, not A's"
    );
    assert!(
        buf[512..].iter().all(|&b| b == GUARD),
        "A's late data reached no client buffer"
    );
    assert_eq!(cache.quarantined_slots(), 0);
    assert_eq!(cache.counters().late_discarded, 1);
    assert!(
        w.notes
            .iter()
            .any(|e| matches!(e, Event::LateDiscarded { .. }))
    );
}

/// This kernel's behaviour: the timed-out request's late reply is REFUSED (the caller's receive
/// deadline settled the reply record), so nothing ever arrives to lift the quarantine. The block
/// service is single-threaded and in order, so the next completed exchange with it proves the
/// timed-out request was processed to the end: the slot is fenced free, and its late data was
/// written only into the quarantined slot, never into a client buffer.
#[test]
fn without_a_late_reply_the_next_completion_fences_the_quarantined_slot() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, obj) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 1, 0)));
    w.fill_client(obj, |_| GUARD);
    w.knobs.delay_next = Some(2);
    w.knobs.drop_held_replies = true;
    let a = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 8, 4, 0));
    assert_eq!(RegStatus::from_u32(a.status), Some(RegStatus::TimedOut));
    assert_eq!(cache.quarantined_slots(), 1);
    // B, then C: each would need a slot; the fence returns A's after B completes.
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 21, 512)));
    assert_eq!(
        w.refused_replies, 1,
        "A's reply was refused, never delivered"
    );
    assert_eq!(
        cache.quarantined_slots(),
        0,
        "B's completion fenced A's slot"
    );
    assert_eq!(cache.counters().fenced, 1);
    assert_eq!(cache.counters().late_discarded, 0);
    let buf = w.client_bytes(obj);
    assert_eq!(&buf[512..1024], &w.backends[0].sector(21)[..]);
    assert!(buf[..512].iter().all(|&b| b == GUARD) && buf[1024..].iter().all(|&b| b == GUARD));
    assert!(
        w.notes
            .iter()
            .any(|e| matches!(e, Event::QuarantineLifted { .. }))
    );
    // Two more timeouts with dropped replies fill both slots; the drain finds nothing, so a
    // request is Busy until the fence — but the fence needs a completion. A completion on a
    // non-staging exchange (GET_INFO) with the same instance fences both.
    for lba in [2u64, 3] {
        w.knobs.delay_next = Some(1_000);
        let r = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, lba, 0));
        assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::TimedOut));
        // The service finishes it now; its reply is refused.
        w.knobs.drop_held_replies = true;
        w.held_until = 0;
        w.release_due();
    }
    assert_eq!(w.refused_replies, 3);
    assert_eq!(cache.quarantined_slots(), 2);
    let busy = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 5, 0));
    assert_eq!(RegStatus::from_u32(busy.status), Some(RegStatus::Busy));
    assert_eq!(cache.get_info(&mut w, 9).status, BlkStatus::Success);
    assert_eq!(cache.quarantined_slots(), 0);
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 5, 0)));
}

/// While a slot is quarantined, the late completion may still write it: the other slot serves,
/// and the quarantined slot is not reused until its completion arrives.
#[test]
fn a_quarantined_slot_is_not_reused_until_its_completion_arrives() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, _) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 1, 0)));
    // Hold the backend for a long time: two requests time out, both slots quarantined.
    w.knobs.delay_next = Some(1_000);
    let a = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 2, 0));
    let b = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 3, 0));
    assert_eq!(RegStatus::from_u32(a.status), Some(RegStatus::TimedOut));
    assert_eq!(RegStatus::from_u32(b.status), Some(RegStatus::TimedOut));
    assert_eq!(cache.quarantined_slots(), 2);
    // No free slot and nothing has arrived: Busy, and nothing is sent.
    let sends = w.sends;
    let c = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 4, 0));
    assert_eq!(RegStatus::from_u32(c.status), Some(RegStatus::Busy));
    assert_eq!(w.sends, sends);
    // The backend catches up; the drain before choosing a slot frees both.
    w.held_until = 0;
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 4, 0)));
    assert_eq!(cache.counters().late_discarded, 2);
}

/// A send the kernel refuses outright (`QueueFull` / `WouldBlock` from NR 6): nothing is
/// received, the slot is free again. (An NR 6 to an endpoint that is merely full parks instead,
/// F18; the live witness's queue step covers that path.)
#[test]
fn a_refused_send_is_answered_without_receiving() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, obj) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 1, 0)));
    // A reply that nobody asked for is waiting; a receive after a failed send would take it.
    w.replies.push_back(Reply::from_slice(&[0xEE; 32]));
    let recvs = w.recvs;
    w.knobs.queue_full_next = true;
    w.fill_client(obj, |_| GUARD);
    let r = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 6, 0));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::QueueFull));
    assert_eq!(w.recvs, recvs, "no receive after a refused send");
    assert_eq!(cache.quarantined_slots(), 0);
    assert!(w.client_bytes(obj).iter().all(|&b| b == GUARD));
    w.knobs.fail_next_send = true;
    let r = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 6, 0));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::Io));
    assert_eq!(w.recvs, recvs);
    // The next exchange discards the stray and is served correctly.
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 6, 0)));
    assert_eq!(&w.client_bytes(obj)[..512], &w.backends[0].sector(6)[..]);
    assert_eq!(cache.counters().stray_discarded, 1);
}

/// GET_INFO, the inline read and the inline write are correlated too: a queued stray or a late
/// reply is skipped, and a timeout is an error for that call only.
#[test]
fn inline_exchanges_skip_strays_and_time_out_cleanly() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    w.replies.push_back(Reply::from_slice(
        &BlkGetInfoReply {
            status: BlkStatus::Success,
            request_id: 0,
            logical_block_size: 4096,
            epoch_lo: 0,
            total_blocks: 999,
            feature_flags: 0,
        }
        .encode(),
    ));
    let info = cache.get_info(&mut w, 5);
    assert_eq!(
        (info.status, info.request_id, info.total_blocks),
        (BlkStatus::Success, 5, 32)
    );
    // Inline read, chunked, through blkcache.
    let mut rebuilt = [0u8; 512];
    for (n, (off, len)) in blk_read_chunks().enumerate() {
        let req = BlkReadRequest {
            request_id: 300 + n as u32,
            sector_offset: off,
            device_id: 1,
            lba: 13,
            byte_len: len,
            _reserved0: 0,
        };
        let r = cache.inline_read(&mut w, &req);
        assert_eq!(
            (r.status, r.request_id),
            (BlkStatus::Success, req.request_id)
        );
        rebuilt[off as usize..(off + len) as usize].copy_from_slice(r.bytes());
    }
    assert_eq!(rebuilt, w.backends[0].sector(13));
    // Inline write at the maximum chunk size, through blkcache to the device.
    let sector: [u8; 512] = core::array::from_fn(|i| (i * 3) as u8);
    let mut off = 0usize;
    let mut last = None;
    while off < 512 {
        let len = (512 - off).min(BLK_WRITE_MAX_CHUNK_BYTES);
        let mut data = [0u8; BLK_WRITE_MAX_CHUNK_BYTES];
        data[..len].copy_from_slice(&sector[off..off + len]);
        let req = BlkWriteRequest {
            request_id: 41,
            flags: if off == 0 { BLK_WRITE_F_FIRST } else { 0 }
                | if off + len == 512 {
                    BLK_WRITE_F_LAST
                } else {
                    0
                },
            device_id: 1,
            lba: 30,
            sector_offset: off as u32,
            data_len: len as u32,
            data,
        };
        assert_eq!(2 + req.encode().unwrap().len() <= 128, true);
        last = Some(cache.inline_write(&mut w, &req));
        off += len;
    }
    let last = last.unwrap();
    assert_eq!(
        (last.status, last.request_id, last.sector_committed),
        (BlkStatus::Success, 41, 1)
    );
    assert_eq!(w.backends[0].sector(30), sector);
    // A timed-out GET_INFO is an error for that call; its late reply is a stray next time.
    w.knobs.delay_next = Some(2);
    assert_eq!(
        cache.get_info(&mut w, 6).status,
        BlkStatus::DeviceUnavailable
    );
    let info = cache.get_info(&mut w, 7);
    assert_eq!((info.status, info.request_id), (BlkStatus::Success, 7));
}

// ── restart: the backend, then the cache ────────────────────────────────────────────────────

/// A replaced block service: the old staging object is released (the old instance's mapping is
/// revoked with it), a new one is registered with the new instance, and a reply from the old
/// instance — even with a matching request id — is never taken as an answer.
#[test]
fn backend_replacement_revokes_old_staging_and_rejects_the_old_instances_replies() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, obj) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 1, 0)));
    let old_live: Vec<u64> = w.backends[0].os.live.keys().copied().collect();
    assert_eq!(
        old_live.len(),
        1,
        "the old instance holds blkcache's staging"
    );
    // A request the old instance holds (it will answer late), then the replacement.
    w.knobs.delay_next = Some(1_000);
    let a = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 2, 0));
    assert_eq!(RegStatus::from_u32(a.status), Some(RegStatus::TimedOut));
    let new = Backend::new(&w.objects, 910, 911, 0xB2);
    w.backends.push(new);
    cache.replace_backend(&mut w, 1, 910, 32).unwrap();
    assert!(
        w.backends[0].os.live.is_empty(),
        "the old instance's staging copy is revoked"
    );
    assert!(w.backends[0].os.maps.is_empty(), "and unmapped");
    assert!(!cache.staging_ready());
    cache.set_backend_admin(1, 911).unwrap();
    // The old instance now answers its held request: it finds its staging copy revoked, touches
    // nothing (`BackendMem` has no mapping to touch), and replies `Stale` with its old epoch.
    w.held_until = w.recvs + 1;
    w.fill_client(obj, |_| GUARD);
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 2, 0)));
    assert_ne!(w.backends[0].sector(2), w.backends[1].sector(2));
    assert_eq!(&w.client_bytes(obj)[..512], &w.backends[1].sector(2)[..]);
    assert!(w.client_bytes(obj)[512..].iter().all(|&b| b == GUARD));
    assert_eq!(
        cache.counters().stray_discarded,
        1,
        "the old instance's reply was a stray"
    );
    assert_eq!(cache.counters().late_discarded, 0);
    assert_eq!(cache.counters().backend_replacements, 1);
    assert!(
        w.notes
            .iter()
            .any(|e| matches!(e, Event::StagingReady { epoch: 0xB2, .. }))
    );
}

/// A replaced blkcache: the client's old `(reg_id, generation)` means nothing to the new
/// instance (a different epoch, a fresh table).
#[test]
fn a_new_cache_instance_refuses_the_old_instances_registrations() {
    let mut w = World::new();
    let mut old = cache_with_backend(&mut w);
    let (id, g, _) = w.register_client(&mut old, CLIENT, REG_DIR_READ_INTO, 1);
    let mut new = Cache::new(0xCB);
    register_backend(&mut new.backends, 1, 900, 512, 32).unwrap();
    new.set_backend_admin(1, 901).unwrap();
    let r = new.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 0, 0));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::Stale));
    assert_eq!(r.epoch, 0xCB);
    assert_ne!(new.epoch(), old.epoch());
}

// ── staging setup is all or nothing ─────────────────────────────────────────────────────────

#[test]
fn a_failed_staging_setup_leaves_nothing_behind() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, _) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    // Allocation fails.
    w.knobs.alloc_fails = true;
    let r = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 0, 0));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::NoMemory));
    w.knobs.alloc_fails = false;
    // The block service does not answer the registration: the staging object is released.
    w.knobs.delay_next = Some(1_000);
    let r = cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 0, 0));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::TimedOut));
    assert!(!cache.staging_ready());
    assert!(!w.maps.contains_key(&STAGING_VA), "staging unmapped");
    assert!(w.backends[0].os.live.is_empty());
    // No admin capability: Unavailable, nothing allocated.
    w.held_until = 0;
    cache.drain(&mut w);
    let mut bare = Cache::new(0xCC);
    register_backend(&mut bare.backends, 1, 900, 512, 32).unwrap();
    let (bid, bg, _) = w.register_client(&mut bare, CLIENT, REG_DIR_READ_INTO, 1);
    let r = bare.reg_io(&mut w, CLIENT, true, &io((bid, bg), 1, 0, 0));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::Unavailable));
}

/// Repeated register / use / unregister cycles leave no registration, mapping or capability.
#[test]
fn repeated_registration_cycles_return_to_baseline() {
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    // Warm: staging is set up by the first transfer and then held for the cache's lifetime.
    let (id, g, _) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 0, 0)));
    cache.clients.unregister(&mut w, CLIENT, id, g).unwrap();
    let baseline_caps = w.caps.len();
    let baseline_maps = w.maps.len();
    for cycle in 0..6u64 {
        let dir = if cycle % 2 == 0 {
            REG_DIR_READ_INTO
        } else {
            REG_DIR_WRITE_FROM
        };
        let (id, g, _) = w.register_client(&mut cache, CLIENT, dir, 1 + (cycle as usize % 3));
        ok(cache.reg_io(
            &mut w,
            CLIENT,
            dir == REG_DIR_READ_INTO,
            &io((id, g), 2, cycle * 3, 512),
        ));
        cache.clients.unregister(&mut w, CLIENT, id, g).unwrap();
        assert_eq!(w.caps.len(), baseline_caps, "cycle {cycle}");
        assert_eq!(w.maps.len(), baseline_maps, "cycle {cycle}");
    }
    assert_eq!(
        cache.counters().staging_setups,
        1,
        "staging is registered once and reused"
    );
}

/// The block service's window layout leaves room for the largest registration.
#[test]
fn windows_fit_the_largest_registration() {
    assert!(REG_WINDOW_STRIDE as u64 >= REG_MAX_PAGES * REG_PAGE_BYTES);
    assert!(STAGING_LEN <= REG_MAX_PAGES * REG_PAGE_BYTES);
}

// ── the witness's forwarded stamp ───────────────────────────────────────────────────────────

/// Without the witness feature the stamp flag is refused like any other witness flag, before any
/// backend traffic and without touching the buffer.
#[cfg(not(feature = "storage-transport-witness"))]
#[test]
fn the_forwarded_stamp_is_refused_outside_witness_builds() {
    use yarm_ipc_abi::regio_abi::REG_IO_F_WITNESS_STAMP_FORWARDED;
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, obj) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    w.fill_client(obj, |_| GUARD);
    let req = RegIoRequest {
        flags: REG_IO_F_WITNESS_STAMP_FORWARDED,
        ..io((id, g), 1, 0, 0)
    };
    let r = cache.reg_io(&mut w, CLIENT, true, &req);
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::BadRequest));
    assert_eq!(w.sends, 0);
    assert!(w.client_bytes(obj).iter().all(|&b| b == GUARD));
}

/// The stamp is written only after the request has been sent to the block service: never on a
/// refused send, never for a write (the client's buffer is not the server's to write), and the
/// block service never sees the bit. A request that then times out leaves exactly the stamp.
#[cfg(feature = "storage-transport-witness")]
#[test]
fn the_forwarded_stamp_follows_a_successful_send_only() {
    use yarm_ipc_abi::regio_abi::REG_IO_F_WITNESS_STAMP_FORWARDED;
    let mut w = World::new();
    let mut cache = cache_with_backend(&mut w);
    let (id, g, obj) = w.register_client(&mut cache, CLIENT, REG_DIR_READ_INTO, 1);
    let (wid, wg, wobj) = w.register_client(&mut cache, CLIENT, REG_DIR_WRITE_FROM, 1);
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 1, 0)));
    let stamped = |reg, request_id| RegIoRequest {
        request_id,
        flags: REG_IO_F_WITNESS_STAMP_FORWARDED,
        ..io(reg, 1, 3, 512)
    };
    // A write may not carry it.
    w.fill_client(wobj, |_| GUARD);
    let sends = w.sends;
    let r = cache.reg_io(&mut w, CLIENT, false, &stamped((wid, wg), 0x4A01));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::BadRequest));
    assert_eq!(w.sends, sends);
    assert!(w.client_bytes(wobj).iter().all(|&b| b == GUARD));
    // A refused send: no stamp, and nothing left armed for the next exchange.
    w.fill_client(obj, |_| GUARD);
    w.knobs.queue_full_next = true;
    let r = cache.reg_io(&mut w, CLIENT, true, &stamped((id, g), 0x4A02));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::QueueFull));
    assert!(w.client_bytes(obj).iter().all(|&b| b == GUARD));
    ok(cache.reg_io(&mut w, CLIENT, true, &io((id, g), 1, 4, 0)));
    assert!(w.client_bytes(obj)[512..].iter().all(|&b| b == GUARD));
    // Sent, then held past the deadline: the stamp and nothing else, at the request's offset.
    w.fill_client(obj, |_| GUARD);
    w.knobs.delay_next = Some(1_000);
    let r = cache.reg_io(&mut w, CLIENT, true, &stamped((id, g), 0x4A03));
    assert_eq!(RegStatus::from_u32(r.status), Some(RegStatus::TimedOut));
    let buf = w.client_bytes(obj);
    assert_eq!(&buf[512..520], &0x4A03u64.to_le_bytes());
    assert!(buf[..512].iter().chain(&buf[520..]).all(|&b| b == GUARD));
    let (_, _, held) = w.held.back().expect("the held request");
    let fwd = RegIoRequest::decode(held).expect("a forwarded request");
    assert_eq!(fwd.flags & REG_IO_F_WITNESS_STAMP_FORWARDED, 0);
    // Answered: the completion's data replaces the stamp.
    w.held_until = 0;
    ok(cache.reg_io(&mut w, CLIENT, true, &stamped((id, g), 0x4A04)));
    assert_eq!(
        &w.client_bytes(obj)[512..1024],
        &w.backends[0].sector(3)[..]
    );
}
