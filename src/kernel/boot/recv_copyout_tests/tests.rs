// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-COPYOUT2 — NR 2 and NR 5 deliver a waiting message into copy-on-write memory, whole, on the
//! first call.
//!
//! The receiver is task 0 on CPU 0, or its fork child. Two senders with address spaces of their
//! own run on CPUs 1 and 2 and send through the production NR 1 and NR 6; every receive goes
//! through the production split dispatcher. The buffers are filled before the fork and nothing
//! touches them until the kernel writes. Another CPU acts where the receive holds no lock
//! ([`cow_hook`]), or from a thread of its own while the receive holds its locks.
//!
//! The hosted build keeps user bytes per (address space, frame), so every check of bytes is bound
//! to the frames and marks as well.

use super::clock_copyout_tests::{
    K, asid_of, assert_private, assert_reconciled, assert_shared, clone_of, cow, fork, map,
    map_read_only, old, owned, page, run, store, unmap, world,
};
use super::cow_hook::{self, Step};
use super::cow_lifetime_tests::{assert_owned, each, end_child, every_cpu_answers, facts};
use super::{CowRecovery, KernelError, KernelState, MemoryObjectKind, kernel_mut, kernel_ref};
use crate::kernel::capabilities::{CapId, CapObject, CapRights, Capability};
use crate::kernel::scheduler::CpuId;
use crate::kernel::syscall::ipc_recv_core::encode_recv_v2_meta;
use crate::kernel::syscall::{Syscall, SyscallError};
use crate::kernel::task::{TaskClass, TaskStatus, ThreadGroupId, WaitReason};
use crate::kernel::trapframe::TrapFrame;
use crate::kernel::vm::{Asid, Mapping, PAGE_SIZE, PageFlags, PhysAddr, VirtAddr};
use crate::runtime::SharedKernel;
extern crate std;
use core::cell::{Cell, RefCell};
use std::boxed::Box;
use std::rc::Rc;
use std::string::String;
use std::sync::mpsc;
use std::time::Duration;
use std::vec::Vec;

/// VM-COPYOUT3 — the same world with the receiver asleep.
#[path = "parked/tests.rs"]
mod parked_tests;

const PG: usize = PAGE_SIZE;
/// Pages `P - PG` to `P + 3 * PG` are the receiver's, filled with [`old`] bytes.
const P: usize = 0x60_0000;
/// A page of the receiver's other thread.
const OTHER_BUF: usize = 0x70_0000;
const RECEIVER: u64 = 0;
/// Another thread of the receiver, on CPU 3.
const OTHER: u64 = 6;
const S1: u64 = 21;
const S2: u64 = 22;
const CPU0: CpuId = CpuId(0);
const CPU3: CpuId = CpuId(3);
/// Where a sender keeps what it sends.
const SEND_BUF: usize = 0x2000;
const NO_CAP: u64 = crate::kernel::ipc::Message::NO_TRANSFER_CAP;

fn cpu_of(tid: u64) -> CpuId {
    CpuId(match tid {
        S1 => 1,
        S2 => 2,
        OTHER => 3,
        _ => 0,
    })
}

// ── The world ────────────────────────────────────────────────────────────────────────────────

struct Ipc {
    k: K,
    ep: usize,
    recv: CapId,
    /// Per sender: its right to send, what it grants, its reply endpoint.
    send: [CapId; 2],
    grant: [CapId; 2],
    granted: [CapObject; 2],
    reply_recv: [CapId; 2],
}

fn who(tid: u64) -> usize {
    usize::from(tid == S2)
}

fn ipc_world(depth: usize) -> Ipc {
    let k = world();
    let asid = asid_of(&k, RECEIVER);
    map(&k, OTHER_BUF, 1);
    let w = k.with(|s| {
        let (ep, send, recv) = s.create_endpoint(depth).expect("endpoint");
        let (_, memory) = s.alloc_anonymous_memory_object().expect("object");
        let (_, _, notification) = s.create_notification(4).expect("notification");
        let mut w = Ipc {
            k: k.clone(),
            ep,
            recv,
            send: [CapId(0); 2],
            grant: [CapId(0); 2],
            granted: [CapObject::Kernel; 2],
            reply_recv: [CapId(0); 2],
        };
        for (i, tid) in [S1, S2].into_iter().enumerate() {
            s.register_task_with_class(tid, TaskClass::App)
                .expect("sender");
            let (own, map_cap) = s.create_user_address_space().expect("asid");
            s.bind_task_asid(tid, own).expect("bind");
            s.map_user_page(
                map_cap,
                VirtAddr(SEND_BUF as u64),
                Mapping {
                    phys: PhysAddr(0x6000 + (i * PG) as u64),
                    flags: PageFlags::USER_RW,
                },
            )
            .expect("map");
            let (_, _, reply) = s.create_endpoint(2).expect("reply endpoint");
            let grant = [memory, notification][i];
            w.send[i] = s.grant_capability_task_to_task(0, send, tid).expect("send");
            w.grant[i] = s
                .grant_capability_task_to_task(0, grant, tid)
                .expect("grant");
            w.granted[i] = s
                .resolve_capability_for_task(tid, w.grant[i])
                .expect("held")
                .object;
            w.reply_recv[i] = s
                .grant_capability_task_to_task(0, reply, tid)
                .expect("reply");
        }
        s.register_task_with_class_in_process(OTHER, TaskClass::App, RECEIVER)
            .expect("thread");
        s.bind_task_asid(OTHER, asid).expect("bind");
        s.with_tcbs_mut(|tcbs| {
            for tcb in tcbs.iter_mut().flatten().filter(|t| t.tid.0 == OTHER) {
                tcb.thread_group_id = ThreadGroupId(RECEIVER);
            }
        });
        for tid in [S1, S2, OTHER] {
            s.bring_up_cpu(cpu_of(tid)).expect("online");
            s.enqueue_on_cpu(cpu_of(tid), tid).expect("enqueue");
            assert_eq!(s.dispatch_next_on_cpu(cpu_of(tid)), Some(tid));
        }
        w
    });
    every_cpu_answers();
    w
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Plain,
    Grant,
    Call,
}
use Kind::{Call, Grant, Plain};

/// A message as its receiver must see it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sent {
    from: u64,
    kind: Kind,
    data: Vec<u8>,
}

fn data(seed: u8, len: usize) -> Vec<u8> {
    // Never a byte that `old` can produce.
    (0..len).map(|i| (seed ^ i as u8) & 0x7F).collect()
}

const OPCODE: u16 = 0x1234;

/// NR 1 or NR 6 by `from`. Whether the sender is blocked afterwards is the caller's to check.
fn send(w: &Ipc, from: u64, kind: Kind, data: &[u8]) -> Sent {
    let mut raw = Vec::new();
    if kind != Plain {
        raw.extend_from_slice(&OPCODE.to_le_bytes());
    }
    raw.extend_from_slice(data);
    let i = who(from);
    let (nr, last) = match kind {
        Plain => (Syscall::IpcSend, NO_CAP as usize),
        Grant => (Syscall::IpcSend, w.grant[i].0 as usize),
        Call => (Syscall::IpcCall, w.reply_recv[i].0 as usize),
    };
    let own = asid_of(&w.k, from);
    let mut f = TrapFrame::new(
        nr as usize,
        [w.send[i].0 as usize, SEND_BUF, raw.len(), 0, 0, last],
    );
    w.k.with_cpu(cpu_of(from), |s| {
        s.write_user_memory_for_asid(own, SEND_BUF, &raw)
            .expect("the sender's page");
        s.handle_trap(super::Trap::Syscall, Some(&mut f))
            .expect("send");
    })
    .expect("online");
    assert!(
        f.error_code().is_none() || status(&w.k, from) != Some(TaskStatus::Running),
        "{kind:?} by {from}: {:?}",
        f.error_code()
    );
    Sent {
        from,
        kind,
        data: data.to_vec(),
    }
}

fn status(k: &SharedKernel, tid: u64) -> Option<TaskStatus> {
    k.with(|s| s.task_status(tid))
}

fn parked(w: &Ipc, tid: u64) -> bool {
    matches!(
        status(&w.k, tid),
        Some(TaskStatus::Blocked(WaitReason::EndpointSend(_)))
    )
}

/// What `from`'s message carried is not kept once the message is gone. No sender here has a second
/// one under way.
fn no_envelope_of(w: &Ipc, from: u64) {
    let kept = w.k.with(|s| {
        s.with_ipc_state(|ipc| {
            let all = ipc.transfer_envelopes.iter().flatten();
            all.filter(|e| e.source_tid.0 == from).count()
        })
    });
    assert_eq!(kept, 0, "the envelope of a message that was taken");
}

fn depth(w: &Ipc) -> usize {
    w.k.with(|s| {
        s.with_ipc_state(|ipc| {
            ipc.endpoints[w.ep]
                .as_ref()
                .map_or(0, |e| kernel_ref(e).queued())
        })
    })
}

// ── A receive ────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nr {
    Two,
    /// NR 5, ticks 0.
    Probe,
    /// NR 5, ticks 50.
    Timed,
}
const NRS: [Nr; 3] = [Nr::Two, Nr::Probe, Nr::Timed];

/// `meta: None` is the plain form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Buf {
    ptr: usize,
    len: usize,
    meta: Option<usize>,
}

/// What the caller finds in its registers: three values, or an error.
type Got = Result<(usize, usize, usize), usize>;

fn frame(nr: Nr, cap: CapId, b: Buf) -> TrapFrame {
    let (mptr, mlen) = b.meta.map_or((0, 0), |m| (m, 40));
    let cap = cap.0 as usize;
    match nr {
        Nr::Two => TrapFrame::new(
            Syscall::IpcRecv as usize,
            [cap, b.ptr, b.len, mptr, mlen, 0],
        ),
        Nr::Probe | Nr::Timed => TrapFrame::new(
            Syscall::IpcRecvTimeout as usize,
            [
                cap,
                b.ptr,
                b.len,
                if nr == Nr::Probe { 0 } else { 50 },
                mptr,
                mlen,
            ],
        ),
    }
}

fn recv_on(k: &SharedKernel, cpu: CpuId, nr: Nr, cap: CapId, b: Buf) -> Got {
    let mut f = frame(nr, cap, b);
    let r = crate::kernel::syscall_split::try_split_dispatch_into_frame(k, cpu, &mut f)
        .legacy()
        .expect("the split route serves every receive");
    match r {
        Err(super::TrapHandleError::Syscall(e)) => Err(e.code()),
        Err(other) => panic!("{other:?}"),
        Ok(()) => match f.error_code() {
            Some(code) => Err(code),
            None => Ok((f.ret0(), f.ret1(), f.ret2())),
        },
    }
}

fn recv(w: &Ipc, nr: Nr, b: Buf) -> Got {
    recv_on(&w.k, CPU0, nr, w.recv, b)
}

/// One receive by the parent with `act` run at each step. Returns the steps passed.
fn recv_with(w: &Ipc, nr: Nr, b: Buf, act: impl FnMut(&K, Step) + 'static) -> (Got, Vec<Step>) {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (inner, steps, mut act) = (w.k.clone(), seen.clone(), act);
    cow_hook::arm(Box::new(move |step| {
        steps.borrow_mut().push(step);
        act(&inner, step);
    }));
    let r = recv(w, nr, b);
    cow_hook::disarm();
    let steps = seen.borrow().clone();
    (r, steps)
}

/// Run `act` at the first `at` only.
fn once(at: Step, mut act: impl FnMut(&K) + 'static) -> impl FnMut(&K, Step) + 'static {
    let done = Cell::new(false);
    move |k, step| {
        if step == at && !done.replace(true) {
            act(k);
        }
    }
}

fn code(e: KernelError) -> Got {
    Err(SyscallError::from(e).code())
}

// ── What is there ────────────────────────────────────────────────────────────────────────────

fn window_of(k: &SharedKernel, asid: Asid) -> Vec<u8> {
    k.with_vm_then_memory_split_mut(|vm, memory| {
        let space = vm.get(asid).expect("space");
        let mut bytes = Vec::with_capacity(4 * PG);
        for va in (P - PG..P + 3 * PG).step_by(PG) {
            let frame = space.resolve(VirtAddr(va as u64)).expect("mapped").phys.0;
            bytes.extend((0..PG as u64).map(|at| {
                memory
                    .user_memory
                    .get(&(asid.0, frame + at))
                    .copied()
                    .unwrap_or(0)
            }));
        }
        bytes
    })
}

fn untouched() -> Vec<u8> {
    (P - PG..P + 3 * PG).map(old).collect()
}

fn put(window: &mut [u8], va: usize, bytes: &[u8]) {
    window[va - (P - PG)..][..bytes.len()].copy_from_slice(bytes);
}

fn same_bytes(got: &[u8], want: &[u8], why: &str) {
    if let Some(i) = (0..got.len()).find(|&i| got[i] != want[i]) {
        panic!(
            "{why}: byte {:#x} is {:#x}, not {:#x}",
            P - PG + i,
            got[i],
            want[i]
        );
    }
}

fn held(k: &SharedKernel, tid: u64, cap: u64) -> Option<Capability> {
    k.resolve_capability_for_task_split(tid, CapId(cap)).ok()
}

fn meta_of(sent: &Sent, cap: u64) -> [u8; 40] {
    use crate::kernel::ipc::Message as M;
    use crate::kernel::syscall::{SYSCALL_RECV_META_REPLY_CAP, SYSCALL_RECV_META_TRANSFERRED_CAP};
    let (opcode, flags, recv_flags) = match sent.kind {
        Plain => (0, 0, 0),
        Grant => (
            OPCODE,
            M::FLAG_CAP_TRANSFER,
            SYSCALL_RECV_META_TRANSFERRED_CAP as u64,
        ),
        Call => (
            OPCODE,
            M::FLAG_REPLY_CAP,
            SYSCALL_RECV_META_REPLY_CAP as u64,
        ),
    };
    encode_recv_v2_meta(
        sent.from,
        opcode,
        flags,
        sent.data.len() as u32,
        cap,
        recv_flags,
        sent.from,
    )
}

/// `got` is the delivery of `sent` to `tid`, and the receiver's memory is what it was with the
/// outputs over it. Returns the capability.
fn delivered(w: &Ipc, tid: u64, b: Buf, got: Got, sent: &Sent) -> u64 {
    delivered_over(w, tid, b, got, sent, untouched())
}

fn delivered_over(w: &Ipc, tid: u64, b: Buf, got: Got, sent: &Sent, mut want: Vec<u8>) -> u64 {
    let (r0, r1, r2) = got.unwrap_or_else(|e| panic!("the first call answered error {e}"));
    assert_eq!(
        r0,
        if b.meta.is_some() {
            0
        } else {
            sent.from as usize
        }
    );
    assert_eq!(r1, sent.data.len());
    no_envelope_of(w, sent.from);
    let cap = r2 as u64;
    if sent.kind == Plain {
        assert_eq!(cap, NO_CAP);
    } else {
        let object = held(&w.k, tid, cap).expect("the receiver holds it").object;
        match sent.kind {
            Grant => assert_eq!(object, w.granted[who(sent.from)]),
            _ => assert!(matches!(object, CapObject::Reply { .. }), "{object:?}"),
        }
    }
    if let Some(m) = b.meta {
        put(&mut want, m, &meta_of(sent, cap));
    }
    put(&mut want, b.ptr, &sent.data);
    same_bytes(&window_of(&w.k, asid_of(&w.k, tid)), &want, "the receiver");
    cap
}

/// The queue, the waiting senders, everything a message can carry, and who can run.
fn ipc_state(w: &Ipc) -> String {
    let mut out = w.k.with(|s| {
        s.with_ipc_state(|ipc| {
            let some = |v: Vec<Option<String>>| {
                v.into_iter()
                    .enumerate()
                    .filter_map(|(i, x)| x.map(|x| std::format!("{i}:{x}")))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            [
                std::format!("{:?}", ipc.endpoints[w.ep].as_ref().map(|e| kernel_ref(e))),
                std::format!("{:?}", ipc.endpoint_sender_waiters[w.ep]),
                std::format!("{:?}", ipc.endpoint_waiters[w.ep]),
                std::format!("{:?}", ipc.endpoint_generations[w.ep]),
                some(
                    ipc.transfer_envelopes
                        .iter()
                        .map(|e| e.map(|e| std::format!("{e:?}")))
                        .collect(),
                ),
                some(
                    ipc.reply_caps
                        .iter()
                        .map(|e| e.map(|e| std::format!("{e:?}")))
                        .collect(),
                ),
                std::format!("{:?}", ipc.notification_refs),
            ]
            .join("\n--\n")
        })
    });
    w.k.with_capability_state_split_mut(|c| {
        for link in kernel_ref(&c.delegated_capability_links).iter().flatten() {
            out.push_str(&std::format!("\nlink {link:?}"));
        }
    });
    for tid in [S1, S2, OTHER, RECEIVER] {
        out.push_str(&std::format!("\n{tid} {:?}", status(&w.k, tid)));
    }
    let queued =
        w.k.with(|s| [0, 1, 2, 3].map(|c| s.runnable_count_on_cpu(CpuId(c))));
    out.push_str(&std::format!("\nqueued {queued:?}"));
    out
}

/// The grant object's counts, or the notification's.
fn grant_refs(w: &Ipc) -> Vec<(u64, u32, u32, u32)> {
    w.k.with_memory_split_mut(|m| {
        m.memory_objects
            .iter()
            .flatten()
            .filter(|o| CapObject::MemoryObject { id: o.id } == w.granted[0])
            .map(|o| (o.id, o.cap_refcount, o.map_refcount, o.pin_refcount))
            .collect()
    })
}

/// A store fault by the receiver: its page is its own afterwards.
fn make_private(k: &K, va: usize) {
    let f = facts(asid_of(k, RECEIVER), RECEIVER, va);
    let r = k.cow_recover_private_copy_split(f);
    assert!(matches!(r, CowRecovery::Committed { .. }), "{r:?}");
}

const ALL: [usize; 4] = [P - PG, P, P + PG, P + 2 * PG];

/// Fork, then make every page private again that is not in `shared`.
fn fork_sharing(w: &Ipc, shared: &[usize]) -> u64 {
    let child = fork(&w.k);
    for va in ALL.into_iter().filter(|va| !shared.contains(va)) {
        make_private(&w.k, va);
    }
    child
}

fn pages(va: usize, len: usize) -> Vec<usize> {
    if len == 0 {
        return Vec::new();
    }
    (va / PG..=(va + len - 1) / PG).map(|p| p * PG).collect()
}

/// Where the outputs are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    TwoPages,
    OnePage,
    PayloadCrosses,
    MetaCrosses,
    BothCross,
}
const LAYOUTS: [Layout; 5] = [
    Layout::TwoPages,
    Layout::OnePage,
    Layout::PayloadCrosses,
    Layout::MetaCrosses,
    Layout::BothCross,
];

fn buffers(layout: Layout, v2: bool, len: usize) -> Buf {
    let (m, ptr) = match layout {
        Layout::TwoPages => (P + 64, P + PG + 64),
        Layout::OnePage => (P + 64, P + 512),
        Layout::PayloadCrosses => (P + 64, P + 2 * PG - len / 2),
        Layout::MetaCrosses => (P + PG - 17, P + 2 * PG + 64),
        Layout::BothCross => (P + PG - 17, P + 2 * PG - len / 2),
    };
    Buf {
        ptr,
        len,
        meta: v2.then_some(m),
    }
}

// ── 1. The first call ────────────────────────────────────────────────────────────────────────

type Case = (Nr, bool, Layout, bool, bool);

fn first_call_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for nr in NRS {
        for v2 in [false, true] {
            for layout in LAYOUTS {
                if !v2 && layout != Layout::TwoPages && layout != Layout::PayloadCrosses {
                    continue;
                }
                for meta_shared in [false, true] {
                    for payload_shared in [false, true] {
                        if (!v2 && meta_shared)
                            || (layout == Layout::OnePage && meta_shared != payload_shared)
                        {
                            continue;
                        }
                        cases.push((nr, v2, layout, meta_shared, payload_shared));
                    }
                }
            }
        }
    }
    cases
}

/// The regression, for one kind of message, over every combination: the call number, the form,
/// where the outputs are and which of them a fork left shared. Writable buffers are the control.
fn first_calls(kind: Kind) {
    run(move || {
        each(
            first_call_cases(),
            |(nr, v2, layout, meta_shared, payload_shared)| {
                let w = ipc_world(4);
                let (first, second) = (data(1, 100), data(2, 9));
                let b = buffers(layout, v2, first.len());
                let sent = send(&w, S1, kind, &first);
                let next = send(&w, S2, Plain, &second);
                let mut shared: Vec<usize> = Vec::new();
                if meta_shared {
                    shared.extend(pages(b.meta.expect("v2"), 40));
                }
                if payload_shared {
                    shared.extend(pages(b.ptr, first.len()));
                }
                shared.sort();
                shared.dedup();
                let child = fork_sharing(&w, &shared);
                let frames: Vec<_> = shared
                    .iter()
                    .map(|va| assert_shared(&w.k, RECEIVER, *va))
                    .collect();
                let (before, mapped) = (owned(&w.k), ALL.map(|va| page(&w.k, RECEIVER, va)));
                let got = recv(&w, nr, b);
                let cap = delivered(&w, RECEIVER, b, got, &sent);
                for (va, frame) in shared.iter().zip(&frames) {
                    assert_private(&w.k, RECEIVER, *va, *frame);
                    assert_eq!(assert_shared(&w.k, child, *va), *frame);
                }
                for (va, was) in ALL.iter().zip(mapped) {
                    if !shared.contains(va) {
                        assert_eq!(page(&w.k, RECEIVER, *va), was, "{va:#x} was not touched");
                    }
                }
                same_bytes(
                    &window_of(&w.k, asid_of(&w.k, child)),
                    &untouched(),
                    "the child",
                );
                assert_eq!(
                    owned(&w.k),
                    before.plus(shared.len()).caps(usize::from(kind != Plain))
                );
                assert_eq!(held(&w.k, child, cap), None);
                assert_eq!(depth(&w), 1, "one message was taken");
                assert_owned(&w.k, 0, &[], "after the call");
                let rest = Buf {
                    ptr: b.ptr,
                    len: 64,
                    meta: None,
                };
                let got = recv(&w, nr, rest).expect("the second message");
                assert_eq!((got.0, got.1), (next.from as usize, next.data.len()));
                assert_eq!(depth(&w), 0);
            },
        );
    });
}

#[test]
fn the_first_call_delivers_a_plain_message() {
    first_calls(Plain);
}

#[test]
fn the_first_call_delivers_a_grant() {
    first_calls(Grant);
}

#[test]
fn the_first_call_delivers_a_call() {
    first_calls(Call);
}

/// The child receives; the parent keeps what it has.
#[test]
fn the_child_receives_into_its_own_copy() {
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for v2 in [false, true] {
                for kind in [Plain, Grant, Call] {
                    cases.push((nr, v2, kind));
                }
            }
        }
        each(cases, |(nr, v2, kind)| {
            let w = ipc_world(4);
            let endpoint = held(&w.k, RECEIVER, w.recv.0).expect("held");
            let child = fork(&w.k);
            // The fork gave the child a capability of its own to the endpoint.
            let theirs = w.k.with(|s| {
                s.snapshot_live_capabilities_for_task(child)
                    .expect("caps")
                    .into_iter()
                    .find(|(_, c)| *c == endpoint)
                    .expect("inherited")
                    .0
            });
            let sent = send(&w, S1, kind, &data(3, 77));
            w.k.with(|s| {
                assert_eq!(s.block_current_on_cpu(CPU0), Some(RECEIVER));
                assert_eq!(s.dispatch_next_on_cpu(CPU0), Some(child));
            });
            let b = buffers(Layout::BothCross, v2, 77);
            let frames = ALL.map(|va| assert_shared(&w.k, child, va));
            let caps_of = |tid| {
                w.k.with(|s| s.snapshot_live_capabilities_for_task(tid))
                    .expect("caps")
                    .into_iter()
                    .collect::<Vec<_>>()
            };
            let theirs_before = caps_of(RECEIVER);
            let got = recv_on(&w.k, CPU0, nr, CapId(theirs.0), b);
            delivered(&w, child, b, got, &sent);
            assert_eq!(caps_of(RECEIVER), theirs_before, "the parent got none");
            for (va, frame) in ALL.into_iter().zip(frames) {
                assert_eq!(assert_shared(&w.k, RECEIVER, va), frame);
            }
            same_bytes(
                &window_of(&w.k, asid_of(&w.k, RECEIVER)),
                &untouched(),
                "the parent",
            );
            assert_owned(&w.k, 0, &[], "after the call");
        });
    });
}

/// Nothing is made private for a payload that is empty, nor for the rest of a longer buffer, and an
/// exact fit fits.
#[test]
fn only_real_outputs_are_prepared() {
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for kind in [Plain, Grant, Call] {
                for v2 in [false, true] {
                    for len in [0, 1, 126] {
                        for rest in [0, PG] {
                            cases.push((nr, kind, v2, len, rest));
                        }
                    }
                }
            }
        }
        each(cases, |(nr, kind, v2, len, rest)| {
            let w = ipc_world(4);
            let sent = send(&w, S1, kind, &data(4, len));
            fork_sharing(&w, &ALL);
            let before = owned(&w.k);
            let b = Buf {
                len: len + rest,
                ..buffers(Layout::TwoPages, v2, 0)
            };
            delivered(&w, RECEIVER, b, recv(&w, nr, b), &sent);
            assert_eq!(cow(&w.k, RECEIVER, P + PG), len == 0, "the payload's page");
            assert_eq!(cow(&w.k, RECEIVER, P), !v2, "the metadata's page");
            assert!(cow(&w.k, RECEIVER, P - PG) && cow(&w.k, RECEIVER, P + 2 * PG));
            assert_eq!(
                owned(&w.k),
                before
                    .plus(usize::from(v2) + usize::from(len != 0))
                    .caps(usize::from(kind != Plain))
            );
        });
    });
}

/// A receive that finds nothing changes nothing, shared pages or not.
#[test]
fn an_empty_endpoint_costs_nothing() {
    run(|| {
        for nr in NRS {
            for v2 in [false, true] {
                let w = ipc_world(4);
                fork_sharing(&w, &ALL);
                let state = (
                    ipc_state(&w),
                    owned(&w.k),
                    ALL.map(|va| page(&w.k, RECEIVER, va)),
                );
                let b = buffers(Layout::BothCross, v2, 64);
                // The hosted build has no parking owner: every empty receive answers here.
                assert_eq!(recv(&w, nr, b), Err(SyscallError::WouldBlock.code()));
                assert_eq!(
                    state,
                    (
                        ipc_state(&w),
                        owned(&w.k),
                        ALL.map(|va| page(&w.k, RECEIVER, va))
                    )
                );
                same_bytes(
                    &window_of(&w.k, asid_of(&w.k, RECEIVER)),
                    &untouched(),
                    "the receiver",
                );
            }
        }
    });
}

/// Metadata and payload that overlap: the payload is written last, as it always was.
#[test]
fn the_payload_wins_where_the_outputs_overlap() {
    run(|| {
        for shared in [false, true] {
            for nr in NRS {
                let w = ipc_world(4);
                let sent = send(&w, S1, Plain, &data(5, 30));
                fork_sharing(&w, if shared { &ALL } else { &[] });
                let b = Buf {
                    ptr: P + PG - 10,
                    len: 30,
                    meta: Some(P + PG - 20),
                };
                delivered(&w, RECEIVER, b, recv(&w, nr, b), &sent);
            }
        }
    });
}

// ── 2. Senders ───────────────────────────────────────────────────────────────────────────────

/// A full queue with a sender waiting, and an emptied queue with a sender still waiting: the
/// message, the refill and exactly one wake.
#[test]
fn a_waiting_sender_goes_on() {
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for v2 in [false, true] {
                for waits in [Plain, Grant, Call] {
                    for drained in [false, true] {
                        // The route that parks an NR 6 is not in hosted builds.
                        if waits != Call {
                            cases.push((nr, v2, waits, drained));
                        }
                    }
                }
            }
        }
        each(cases, |(nr, v2, waits, drained)| {
            let w = ipc_world(1);
            let first = send(&w, S1, Plain, &data(6, 50));
            let second = send(&w, S2, waits, &data(7, 60));
            assert!(parked(&w, S2), "{:?}", status(&w.k, S2));
            if drained {
                // The receiver was here between the sender's look at the queue and its wait.
                w.k.with(|s| {
                    s.with_ipc_state_mut(|ipc| {
                        kernel_mut(ipc.endpoints[w.ep].as_mut().expect("endpoint"))
                            .recv()
                            .expect("the first");
                    })
                });
            }
            fork_sharing(&w, &ALL);
            let runnable = || {
                w.k.with(|s| s.runnable_count_on_cpu(CPU0) + s.runnable_count_on_cpu(CpuId(2)))
            };
            let ready = runnable();
            let b = buffers(Layout::BothCross, v2, 60);
            let got = recv(&w, nr, b);
            delivered(&w, RECEIVER, b, got, if drained { &second } else { &first });
            assert_eq!(status(&w.k, S2), Some(TaskStatus::Runnable));
            assert_eq!(runnable(), ready + 1, "woken once");
            assert_eq!(depth(&w), usize::from(!drained));
            if !drained {
                let over = window_of(&w.k, asid_of(&w.k, RECEIVER));
                let got = recv(&w, nr, b);
                delivered_over(&w, RECEIVER, b, got, &second, over);
                assert_eq!(runnable(), ready + 1, "and not again");
            }
            assert_eq!(depth(&w), 0);
            assert_eq!(
                recv(&w, Nr::Probe, b),
                Err(SyscallError::WouldBlock.code()),
                "nothing twice"
            );
            assert_owned(&w.k, 0, &[], "after both");
        });
    });
}

/// Two senders say the same thing. Only the owner tells the messages apart.
#[test]
fn equal_messages_keep_their_owners() {
    run(|| {
        for nr in NRS {
            for order in [[S1, S2], [S2, S1]] {
                let w = ipc_world(4);
                let sent = order.map(|from| send(&w, from, Plain, &data(8, 24)));
                fork_sharing(&w, &ALL);
                let b = buffers(Layout::TwoPages, true, 24);
                delivered(&w, RECEIVER, b, recv(&w, nr, b), &sent[0]);
                delivered(&w, RECEIVER, b, recv(&w, nr, b), &sent[1]);
            }
        }
    });
}

/// NR 7 with what a call carried.
fn reply(w: &Ipc, cap: u64, bytes: &[u8]) -> Option<usize> {
    let asid = asid_of(&w.k, RECEIVER);
    let mut f = TrapFrame::new(
        Syscall::IpcReply as usize,
        [cap as usize, OTHER_BUF, bytes.len(), 0, 0, NO_CAP as usize],
    );
    w.k.with_cpu(CPU0, |s| {
        s.write_user_memory_for_asid(asid, OTHER_BUF, bytes)
            .expect("writable");
        s.handle_trap(super::Trap::Syscall, Some(&mut f))
            .expect("NR 7");
    })
    .expect("online");
    f.error_code()
}

/// The capability that arrives with a call answers it, once, and everything ends clean.
#[test]
fn a_call_received_into_shared_memory_is_answered_once() {
    run(|| {
        for nr in NRS {
            for v2 in [false, true] {
                let w = ipc_world(4);
                let child = fork_sharing(&w, &ALL);
                make_private(&w.k, OTHER_BUF);
                let sent = send(&w, S1, Call, &data(9, 33));
                let b = buffers(Layout::BothCross, v2, 33);
                let cap = delivered(&w, RECEIVER, b, recv(&w, nr, b), &sent);
                assert_eq!(reply(&w, cap, b"yes"), None, "the reply");
                assert!(reply(&w, cap, b"no").is_some(), "a second reply");
                let own = asid_of(&w.k, S1);
                let got = recv_on(
                    &w.k,
                    cpu_of(S1),
                    Nr::Probe,
                    w.reply_recv[0],
                    Buf {
                        ptr: SEND_BUF,
                        len: 8,
                        meta: None,
                    },
                )
                .expect("the answer");
                assert_eq!((got.0, got.1), (RECEIVER as usize, 3));
                let answer = w.k.with(|s| {
                    s.read_user_memory_for_asid(own, SEND_BUF, 3).expect("read")[..3].to_vec()
                });
                assert_eq!(answer, b"yes");
                end_child(&w.k, child);
                assert_owned(&w.k, 0, &[], "after the child");
            }
        }
    });
}

// ── 3. A fork beside the receive ─────────────────────────────────────────────────────────────

/// When the sibling of [`fork_beside`] starts its fork.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fork {
    /// Just before the kernel writes output byte `n`.
    AtByte(usize),
    /// After the receive has returned: nothing overlaps.
    Afterwards,
}

struct Beside {
    got: Got,
    child: Asid,
    /// The sibling found the VM lock held while the receive was between two bytes of its output.
    waited: bool,
    /// Its clone was done before the next byte was written.
    overtook: bool,
}

/// One receive, and a fork by a sibling on a CPU of its own. The receive goes on only when the
/// sibling either waits for the VM lock or is done: nothing here depends on how long a thread takes.
fn fork_beside(w: &Ipc, nr: Nr, b: Buf, when: Fork) -> Beside {
    enum Says {
        Waits,
        Done(Asid),
    }
    let k: &SharedKernel = &w.k;
    let parent = asid_of(&w.k, RECEIVER);
    let vm_lock = w.k.with(|s| {
        // SAFETY: only the address of a field is taken.
        unsafe { super::KernelState::vm_split_mut_ptrs_from_raw(s) }.0 as usize
    });
    let (go, started) = mpsc::channel::<()>();
    let (say, says) = mpsc::channel::<Says>();
    let says = Rc::new(says);
    let first = Rc::new(RefCell::new(None));
    let got = std::thread::scope(|scope| {
        scope.spawn(move || {
            if started.recv().is_err() {
                return;
            }
            let (waits, told) = (say.clone(), Cell::new(false));
            crate::kernel::lock::wait_watch::watch(Some(Box::new(move |lock| {
                if lock == vm_lock && !told.replace(true) {
                    let _ = waits.send(Says::Waits);
                }
            })));
            let token = k.clone_address_space_cow_split(parent, 7).expect("clone");
            crate::kernel::lock::wait_watch::watch(None);
            let _ = say.send(Says::Done(token.child_asid));
        });
        if let Fork::AtByte(cut) = when {
            let (go, says, first, count) = (go.clone(), says.clone(), first.clone(), Cell::new(0));
            cow_hook::watch_bytes(Some(Box::new(move |_| {
                if count.replace(count.get() + 1) == cut {
                    go.send(()).expect("the sibling is there");
                    let said = says.recv_timeout(Duration::from_secs(20));
                    *first.borrow_mut() = Some(said.expect("it waits or is done"));
                }
            })));
        }
        let got = recv(w, nr, b);
        cow_hook::watch_bytes(None);
        if when == Fork::Afterwards {
            go.send(()).expect("the sibling is there");
        }
        drop(go);
        got
    });
    let said = first.borrow_mut().take();
    let overtook = matches!(said, Some(Says::Done(_)));
    let mut waited = matches!(said, Some(Says::Waits));
    let mut child = match said {
        Some(Says::Done(child)) => Some(child),
        _ => None,
    };
    while child.is_none() {
        match says.try_recv().expect("the fork ran") {
            Says::Done(asid) => child = Some(asid),
            Says::Waits => waited = true,
        }
    }
    Beside {
        got,
        child: child.expect("set"),
        waited,
        overtook,
    }
}

/// What the child of [`fork_beside`] has: all of the output, or a panic.
fn child_has_all(w: &Ipc, b: Buf, r: &Beside, sent: &Sent) {
    let cap = r.got.map_or(NO_CAP, |r| r.2 as u64);
    let mut all = untouched();
    if let Some(m) = b.meta {
        put(&mut all, m, &meta_of(sent, cap));
    }
    put(&mut all, b.ptr, &sent.data);
    same_bytes(
        &window_of(&w.k, r.child),
        &all,
        "the child has a part of the output",
    );
}

/// A sibling forks just before the kernel writes output byte `cut`, from its own CPU, for every
/// byte of the output. Each time it is seen to wait for the lock that the writer holds, and its
/// child gets all of the output.
#[test]
fn a_fork_during_the_output_gets_all_or_nothing() {
    run(|| {
        let mut cases = Vec::new();
        for (v2, bytes) in [(true, 110), (false, 70)] {
            for layout in [Layout::TwoPages, Layout::BothCross] {
                for cut in 0..bytes {
                    cases.push((Nr::Two, v2, layout, Plain, cut));
                }
                for nr in NRS {
                    for kind in [Plain, Grant] {
                        for cut in [0, 1, 39, 40, 41, bytes - 1] {
                            cases.push((nr, v2, layout, kind, cut));
                        }
                    }
                }
            }
        }
        cases.retain(|c| c.1 || c.4 < 70);
        each(cases, |(nr, v2, layout, kind, cut)| {
            let w = ipc_world(4);
            let sent = send(&w, S1, kind, &data(10, 70));
            let b = buffers(layout, v2, 70);
            let r = fork_beside(&w, nr, b, Fork::AtByte(cut));
            assert!(!r.overtook, "a clone between two bytes");
            assert!(r.waited, "no overlap was seen: the case shows nothing");
            child_has_all(&w, b, &r, &sent);
            delivered(&w, RECEIVER, b, r.got, &sent);
        });
    });
}

/// The control of the one above: a fork that runs after the receive has the same child and the same
/// bytes, and is not taken for one that overlapped.
#[test]
fn a_fork_after_the_output_is_not_counted_as_contention() {
    run(|| {
        for v2 in [false, true] {
            let w = ipc_world(4);
            let sent = send(&w, S1, Plain, &data(10, 70));
            let b = buffers(Layout::BothCross, v2, 70);
            let r = fork_beside(&w, Nr::Two, b, Fork::Afterwards);
            assert!(!r.waited && !r.overtook, "nothing overlapped");
            child_has_all(&w, b, &r, &sent);
            delivered(&w, RECEIVER, b, r.got, &sent);
        }
    });
}

/// A complete fork at each point of the receive where no lock is held. The page is shared before,
/// or becomes shared only then.
#[test]
fn a_fork_between_the_steps_costs_a_round_and_nothing_else() {
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for kind in [Plain, Grant, Call] {
                for at in [
                    Step::BeforeWrite,
                    Step::Observed,
                    Step::BeforeCopy,
                    Step::BeforeInstall,
                    Step::Installed,
                ] {
                    for nth in [1, 2] {
                        cases.push((nr, kind, at, nth));
                    }
                }
            }
        }
        each(cases, |(nr, kind, at, nth)| {
            let w = ipc_world(4);
            let sent = send(&w, S1, kind, &data(11, 90));
            let first = fork_sharing(&w, &ALL);
            let second = Rc::new(Cell::new(None));
            let (slot, passed) = (second.clone(), Cell::new(0));
            let b = buffers(Layout::BothCross, true, 90);
            let (got, _) = recv_with(&w, nr, b, move |k, step| {
                if step == at {
                    passed.set(passed.get() + 1);
                    if passed.get() == nth {
                        slot.set(Some(fork(k)));
                    }
                }
            });
            delivered(&w, RECEIVER, b, got, &sent);
            for child in [first, second.get().expect("the fork ran")] {
                same_bytes(
                    &window_of(&w.k, asid_of(&w.k, child)),
                    &untouched(),
                    "a child from before the commit",
                );
            }
            assert_eq!(depth(&w), 0);
            assert_owned(&w.k, 0, &[], "after the call");
        });
    });
}

// ── 4. Nothing is lost ───────────────────────────────────────────────────────────────────────

/// Take what a private page needs, all but `leave` of it. Dropping the result gives it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Out {
    Frames,
    Slots,
    /// Memory objects, while frames and slots are left.
    Objects,
}

struct Taken {
    k: K,
    frames: Vec<u64>,
    caps: Vec<CapId>,
    objects: Vec<u64>,
}

fn take(k: &K, out: Out, leave: usize) -> Taken {
    let mut t = Taken {
        k: k.clone(),
        frames: Vec::new(),
        caps: Vec::new(),
        objects: Vec::new(),
    };
    let max = k.runtime_capacity_config_split_read().max_memory_objects;
    k.with(|s| match out {
        // Entries of the real table, of the kind that names a part of the initrd: it takes no frame.
        Out::Objects => s.with_memory_state_mut(|m| {
            let part = MemoryObjectKind::InitramfsFileSlice {
                initrd_offset: 0,
                file_len: 1,
            };
            while let Ok(id) =
                KernelState::create_memory_object_slot_locked(m, PhysAddr(0), PAGE_SIZE, part, max)
            {
                t.objects.push(id);
            }
        }),
        Out::Frames => {
            while let Ok(pa) = s.alloc_user_data_frame() {
                t.frames.push(pa);
            }
        }
        Out::Slots => {
            let cnode = s.task_cnode(RECEIVER).expect("cnode");
            let filler = Capability::new(CapObject::Kernel, CapRights::READ);
            while let Ok(cap) = s.mint_capability_in_cnode(cnode, filler) {
                t.caps.push(cap);
            }
        }
    });
    t.give(leave);
    t
}

impl Taken {
    fn give(&mut self, n: usize) {
        let cnode = self.k.task_cnode_split(RECEIVER).expect("cnode");
        for _ in 0..n {
            if let Some(pa) = self.frames.pop() {
                self.k
                    .with_memory_split_mut(|m| kernel_mut(&mut m.frame_allocator).free_frame(pa))
                    .expect("taken");
            }
            if let Some(cap) = self.caps.pop() {
                self.k
                    .rollback_minted_cap_split(cnode, cap, CapObject::Kernel);
            }
            if let Some(id) = self.objects.pop() {
                self.k.with_memory_split_mut(|m| {
                    let slot = m.memory_objects.iter_mut();
                    let slot = slot.filter(|o| o.is_some_and(|o| o.id == id));
                    *slot.last().expect("taken") = None;
                });
            }
        }
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.give(
            self.frames
                .len()
                .max(self.caps.len())
                .max(self.objects.len()),
        );
    }
}

/// What is left of what a private page needs: frames (up to 9, by taking them: the allocator can run
/// out of entries for their owners before it runs out of memory), objects, slots of the receiver.
fn left(k: &K) -> [usize; 3] {
    let max = k.runtime_capacity_config_split_read().max_memory_objects;
    let cnode = k.task_cnode_split(RECEIVER).expect("cnode");
    k.with(|s| {
        let slots = s.with_capability_state(|c| {
            let space = c.cnode_spaces.iter().flatten().find(|sp| sp.id == cnode);
            let space = kernel_ref(&space.expect("space").cspace);
            space.capacity() - space.occupied_slots()
        });
        let taken: Vec<u64> = (0..9)
            .map_while(|_| s.alloc_user_data_frame().ok())
            .collect();
        s.with_memory_state_mut(|m| {
            for pa in &taken {
                kernel_mut(&mut m.frame_allocator)
                    .free_frame(*pa)
                    .expect("taken");
            }
            let objects = m.memory_objects.iter().flatten().count();
            [taken.len(), max - objects, slots]
        })
    })
}

/// The pages cannot be made private: out of frames, objects or slots, at the first page or later; a CPU
/// that does not answer; a fork in every round. The message, its order, what it carries and the
/// waiting sender are as they were, no byte changed, and the same call then gets the message.
#[test]
fn a_page_that_cannot_be_prepared_costs_no_message() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Why {
        Lacks(Out, usize),
        NoAnswer,
        Forks,
    }
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for v2 in [false, true] {
                for kind in [Plain, Grant, Call] {
                    for why in [
                        Why::Lacks(Out::Frames, 0),
                        Why::Lacks(Out::Frames, 1),
                        Why::Lacks(Out::Slots, 0),
                        Why::Lacks(Out::Slots, 1),
                        Why::Lacks(Out::Objects, 0),
                        Why::Lacks(Out::Objects, 1),
                        Why::NoAnswer,
                        Why::Forks,
                    ] {
                        cases.push((nr, v2, kind, why));
                    }
                }
            }
        }
        each(cases, |(nr, v2, kind, why)| {
            let w = ipc_world(1);
            let sent = send(&w, S1, kind, &data(12, 80));
            let next = send(&w, S2, Grant, &data(12, 80));
            assert!(parked(&w, S2));
            // A fork protects the pages again only if it finds one that can be written.
            fork_sharing(&w, if why == Why::Forks { &ALL[1..] } else { &ALL });
            let b = buffers(Layout::BothCross, v2, 80);
            let (state, refs, mapped) = (
                ipc_state(&w),
                grant_refs(&w),
                ALL.map(|va| page(&w.k, RECEIVER, va)),
            );
            let mut taken = match why {
                Why::Lacks(out, leave) => Some(take(&w.k, out, leave)),
                _ => None,
            };
            if why == Why::NoAnswer {
                cow_hook::answer_with(Some(Rc::new(|_, _, _| false)));
            }
            if let Why::Lacks(out, leave) = why {
                // The error is the same for all three. This is what tells them apart.
                let [frames, objects, slots] = left(&w.k);
                match out {
                    Out::Frames => assert!(frames == leave && objects > 8 && slots > 8),
                    Out::Objects => assert!(frames > 8 && objects == leave && slots > 8),
                    Out::Slots => assert!(frames > 8 && objects > 8 && slots == leave),
                }
            }
            let (got, steps) = recv_with(&w, nr, b, move |k, step| {
                if why == Why::Forks && step == Step::BeforeInstall {
                    // A fork that fails: the pages stay shared, but the copy in hand is stale.
                    k.rollback_cow_clone_split(&clone_of(k));
                }
            });
            every_cpu_answers();
            assert_eq!(
                got,
                match why {
                    // The last slot is kept for the capability, so no page takes it.
                    Why::Lacks(Out::Slots, _) if kind != Plain => code(KernelError::CapabilityFull),
                    Why::Lacks(..) => code(KernelError::MemoryObjectFull),
                    Why::NoAnswer | Why::Forks => code(KernelError::WouldBlock),
                }
            );
            assert_eq!(ipc_state(&w), state, "messages, senders and records");
            assert_eq!(grant_refs(&w), refs, "what is granted");
            same_bytes(
                &window_of(&w.k, asid_of(&w.k, RECEIVER)),
                &untouched(),
                "the receiver",
            );
            let private = ALL
                .iter()
                .zip(mapped)
                .filter(|(va, was)| page(&w.k, RECEIVER, **va) != *was)
                .count();
            match why {
                Why::Lacks(Out::Slots, _) if kind != Plain => assert_eq!(private, 0),
                Why::Lacks(_, leave) => assert_eq!(private, leave, "one page a unit"),
                Why::NoAnswer => assert_eq!(private, 0),
                Why::Forks => assert_eq!(
                    steps.iter().filter(|s| **s == Step::BeforeWrite).count(),
                    16,
                    "bounded"
                ),
            }
            if let Some(taken) = &mut taken {
                taken.give(8);
            }
            delivered(&w, RECEIVER, b, recv(&w, nr, b), &sent);
            assert_eq!(status(&w.k, S2), Some(TaskStatus::Runnable));
            let over = window_of(&w.k, asid_of(&w.k, RECEIVER));
            delivered_over(&w, RECEIVER, b, recv(&w, nr, b), &next, over);
            assert_eq!(depth(&w), 0);
            drop(taken);
            assert_owned(&w.k, 0, &[], "after both");
        });
    });
}

/// One slot is left, and both a private page and the message's capability want it: the message
/// stays, however often the caller asks. The same when another thread takes the last slots while
/// the page is being prepared.
#[test]
fn a_private_page_does_not_take_the_capabilitys_slot() {
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for v2 in [false, true] {
                for kind in [Grant, Call] {
                    for late in [false, true] {
                        cases.push((nr, v2, kind, late));
                    }
                }
            }
        }
        each(cases, |(nr, v2, kind, late)| {
            let w = ipc_world(1);
            let sent = send(&w, S1, kind, &data(13, 40));
            send(&w, S2, Plain, &data(14, 40));
            let b = buffers(Layout::OnePage, v2, 40);
            fork_sharing(&w, &ALL);
            let state = ipc_state(&w);
            let taken = Rc::new(RefCell::new(None));
            if late {
                let slot = taken.clone();
                let (got, _) = recv_with(
                    &w,
                    nr,
                    b,
                    once(Step::Installed, move |k| {
                        *slot.borrow_mut() = Some(take(k, Out::Slots, 0));
                    }),
                );
                assert_eq!(got, code(KernelError::CapabilityFull));
                assert_eq!(ipc_state(&w), state);
            } else {
                *taken.borrow_mut() = Some(take(&w.k, Out::Slots, 1));
                for _ in 0..3 {
                    assert_eq!(recv(&w, nr, b), code(KernelError::CapabilityFull));
                    assert_eq!(ipc_state(&w), state);
                    assert!(cow(&w.k, RECEIVER, P), "not made private in vain");
                }
            }
            same_bytes(
                &window_of(&w.k, asid_of(&w.k, RECEIVER)),
                &untouched(),
                "the receiver",
            );
            taken.borrow_mut().as_mut().expect("taken").give(1);
            delivered(&w, RECEIVER, b, recv(&w, nr, b), &sent);
            assert_eq!(status(&w.k, S2), Some(TaskStatus::Runnable));
            drop(taken.borrow_mut().take());
            assert_owned(&w.k, 0, &[], "after");
        });
    });
}

/// Another thread takes the message while the first prepares its pages. The first gets the next
/// one, or nothing; no message is lost or seen twice.
#[test]
fn a_competing_receiver_takes_its_own_message() {
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for at in [
                Step::BeforeWrite,
                Step::Observed,
                Step::BeforeCopy,
                Step::BeforeInstall,
                Step::Installed,
            ] {
                for kinds in [[Plain, Grant], [Grant, Plain], [Call, Call]] {
                    for messages in [1, 2] {
                        cases.push((nr, at, kinds, messages));
                    }
                }
            }
        }
        each(cases, |(nr, at, kinds, messages)| {
            let w = ipc_world(4);
            let sent: Vec<Sent> = [S1, S2]
                .into_iter()
                .zip(kinds)
                .take(messages)
                .map(|(from, kind)| send(&w, from, kind, &data(15, 20)))
                .collect();
            let recv_cap = w.recv;
            let taken = Rc::new(Cell::new(None));
            let slot = taken.clone();
            let b = buffers(Layout::BothCross, true, 20);
            fork_sharing(&w, &ALL);
            make_private(&w.k, OTHER_BUF);
            let (got, _) = recv_with(
                &w,
                nr,
                b,
                once(at, move |k| {
                    let theirs = Buf {
                        ptr: OTHER_BUF,
                        len: 64,
                        meta: None,
                    };
                    slot.set(Some(recv_on(k, CPU3, Nr::Probe, recv_cap, theirs)));
                }),
            );
            let theirs = taken.get().expect("it ran").expect("the first message");
            assert_eq!((theirs.0, theirs.1), (S1 as usize, 20));
            if messages == 2 {
                delivered(&w, RECEIVER, b, got, &sent[1]);
            } else {
                assert_eq!(got, Err(SyscallError::WouldBlock.code()));
                same_bytes(
                    &window_of(&w.k, asid_of(&w.k, RECEIVER)),
                    &untouched(),
                    "the receiver",
                );
            }
            assert_eq!(depth(&w), 0);
            assert_owned(&w.k, 0, &[], "after both");
        });
    });
}

/// The endpoint is destroyed, and another one takes its slot, while the pages are prepared. The
/// capability names the old one, so nothing of the new one is read.
#[test]
fn a_replaced_endpoint_is_not_read() {
    run(|| {
        for nr in NRS {
            for at in [
                Step::BeforeWrite,
                Step::BeforeCopy,
                Step::BeforeInstall,
                Step::Installed,
            ] {
                let w = ipc_world(4);
                send(&w, S1, Plain, &data(16, 20));
                fork_sharing(&w, &ALL);
                let ep = w.ep;
                let b = buffers(Layout::TwoPages, true, 20);
                let (got, _) = recv_with(
                    &w,
                    nr,
                    b,
                    once(at, move |k| {
                        k.with(|s| {
                            s.destroy_endpoint(ep).expect("destroy");
                            let (new, send, _) = s.create_endpoint(4).expect("endpoint");
                            assert_eq!(new, ep, "the slot is used again");
                            s.ipc_send(
                                send,
                                crate::kernel::ipc::Message::new(9, b"not yours").expect("m"),
                            )
                            .expect("send");
                        });
                    }),
                );
                assert_eq!(got, code(KernelError::StaleCapability), "{nr:?} {at:?}");
                assert_eq!(depth(&w), 1, "the other endpoint's message is there");
                same_bytes(
                    &window_of(&w.k, asid_of(&w.k, RECEIVER)),
                    &untouched(),
                    "the receiver",
                );
            }
        }
    });
}

/// The destination is unmapped, replaced, or written by a sibling while it is prepared.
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
        for nr in NRS {
            for act in [Act::Store, Act::Remap, Act::Unmap] {
                for at in [
                    Step::BeforeWrite,
                    Step::Observed,
                    Step::BeforeCopy,
                    Step::BeforeInstall,
                    Step::Installed,
                ] {
                    cases.push((nr, act, at));
                }
            }
        }
        each(cases, |(nr, act, at)| {
            let w = ipc_world(4);
            let sent = send(&w, S1, Plain, &data(17, 20));
            fork_sharing(&w, &[P]);
            let b = buffers(Layout::OnePage, true, 20);
            let (got, _) = recv_with(
                &w,
                nr,
                b,
                once(at, move |k| match act {
                    Act::Store => {
                        if !page(k, RECEIVER, P).expect("mapped").flags.write {
                            make_private(k, P);
                        }
                        store(k, asid_of(k, RECEIVER), P + 2000, &[0x5A; 8]);
                    }
                    Act::Remap => {
                        unmap(k, P);
                        map(k, P, 1);
                    }
                    Act::Unmap => unmap(k, P),
                }),
            );
            if act == Act::Unmap {
                // An invalid metadata pointer, as if it had never been mapped.
                assert_eq!(got, Err(SyscallError::PageFault.code()));
                assert_eq!(depth(&w), 0);
            } else {
                let mut want = untouched();
                if act == Act::Store {
                    put(&mut want, P + 2000, &[0x5A; 8]);
                }
                delivered_over(&w, RECEIVER, b, got, &sent, want);
            }
            assert_reconciled(&w.k, &[]);
        });
    });
}

// ── 5. What was refused stays refused ────────────────────────────────────────────────────────

const NOWHERE: usize = 0x50_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bad {
    Meta(usize),
    Payload(usize),
    PayloadSecondPage,
    Short,
}

/// Genuinely bad arguments: the message is taken, the sender goes on, and the answer, the
/// capability and the fault record are what they always were. The good buffer may be shared.
#[test]
fn bad_arguments_keep_their_answers() {
    run(|| {
        let mut cases = Vec::new();
        // The two forms of NR 5 differ in nothing here.
        for nr in [Nr::Two, Nr::Timed] {
            for v2 in [false, true] {
                for kind in [Plain, Grant, Call] {
                    for bad in [
                        Bad::Meta(NOWHERE),
                        Bad::Meta(OTHER_BUF + PG - 20),
                        Bad::Meta(usize::MAX - 19),
                        Bad::Payload(NOWHERE),
                        Bad::Payload(usize::MAX - 19),
                        Bad::Payload(0),
                        Bad::PayloadSecondPage,
                        Bad::Short,
                    ] {
                        for shared in [false, true] {
                            if v2 || !matches!(bad, Bad::Meta(_)) {
                                cases.push((nr, v2, kind, bad, shared));
                            }
                        }
                    }
                }
            }
        }
        each(cases, |(nr, v2, kind, bad, shared)| {
            let w = ipc_world(1);
            let sent = send(&w, S1, kind, &data(18, 40));
            let next = send(&w, S2, Plain, &data(19, 11));
            assert!(parked(&w, S2));
            fork_sharing(&w, if shared { &ALL } else { &[] });
            let mut b = buffers(Layout::TwoPages, v2, 40);
            match bad {
                Bad::Meta(at) => b.meta = Some(at),
                Bad::Payload(at) => b.ptr = at,
                Bad::PayloadSecondPage => b.ptr = P + 3 * PG - 20,
                Bad::Short => b.len = 39,
            }
            let slots = owned(&w.k);
            let got = recv(&w, nr, b);
            let refused = if bad == Bad::Short {
                SyscallError::InvalidArgs
            } else {
                SyscallError::PageFault
            };
            assert_eq!(got, Err(refused.code()));
            no_envelope_of(&w, S1);
            assert_eq!(depth(&w), 1, "taken, and the next one moved up");
            assert_eq!(status(&w.k, S2), Some(TaskStatus::Runnable), "woken");
            let payload_bad = !matches!(bad, Bad::Short | Bad::Meta(_));
            let kept = usize::from(kind != Plain && payload_bad);
            let private = usize::from(shared && v2 && !matches!(bad, Bad::Meta(_)));
            assert_eq!(
                owned(&w.k),
                slots.plus(private).caps(kept),
                "the capability stays only with a payload fault"
            );
            let fault = w.k.with(|s| s.last_fault());
            assert_eq!(
                fault.map(|f| f.addr.0),
                payload_bad.then_some(b.ptr as u64),
                "{fault:?}"
            );
            // The metadata is written first, whatever the payload does.
            let bytes = window_of(&w.k, asid_of(&w.k, RECEIVER));
            let mut want = untouched();
            if v2 && !matches!(bad, Bad::Meta(_)) {
                let at = b.meta.expect("v2") - (P - PG);
                let cap = u64::from_le_bytes(bytes[at + 16..at + 24].try_into().expect("8"));
                put(&mut want, b.meta.expect("v2"), &meta_of(&sent, cap));
                assert_eq!(
                    held(&w.k, RECEIVER, cap).is_some(),
                    kept == 1,
                    "the metadata names what the receiver holds"
                );
            }
            let end = if bad == Bad::PayloadSecondPage {
                b.ptr - (P - PG)
            } else {
                bytes.len()
            };
            same_bytes(&bytes[..end], &want, "the receiver");
            assert_owned(&w.k, 0, &[], "after the refusal");
            let ok = buffers(Layout::TwoPages, false, 40);
            let got = recv(&w, nr, ok).expect("the next one");
            assert_eq!((got.0, got.1), (next.from as usize, 11));
        });
    });
}

/// The two differences of a refused call, both in memory it does not vouch for: a payload that
/// does not fit its mapping leaves no first part, and a short buffer's metadata names no
/// capability.
#[test]
fn a_refused_call_leaves_no_loose_ends() {
    run(|| {
        for nr in NRS {
            for v2 in [false, true] {
                let w = ipc_world(4);
                send(&w, S1, Plain, &data(20, 40));
                let b = Buf {
                    ptr: P + 3 * PG - 20,
                    ..buffers(Layout::TwoPages, v2, 40)
                };
                assert_eq!(recv(&w, nr, b), Err(SyscallError::PageFault.code()));
                let bytes = window_of(&w.k, asid_of(&w.k, RECEIVER));
                same_bytes(
                    &bytes[4 * PG - 20..],
                    &untouched()[4 * PG - 20..],
                    "payload",
                );
            }
            for kind in [Grant, Call] {
                let w = ipc_world(4);
                let sent = send(&w, S1, kind, &data(20, 40));
                let b = Buf {
                    len: 39,
                    ..buffers(Layout::TwoPages, true, 40)
                };
                assert_eq!(recv(&w, nr, b), Err(SyscallError::InvalidArgs.code()));
                let mut want = untouched();
                put(&mut want, b.meta.expect("v2"), &meta_of(&sent, NO_CAP));
                same_bytes(
                    &window_of(&w.k, asid_of(&w.k, RECEIVER)),
                    &want,
                    "no dead capability",
                );
            }
        }
    });
}

/// A page nobody may write is not copied for a receive.
#[test]
fn a_read_only_page_is_not_a_destination() {
    run(|| {
        for nr in NRS {
            let w = ipc_world(4);
            send(&w, S1, Plain, &data(21, 8));
            unmap(&w.k, P + PG);
            let frame = map_read_only(&w.k, P + PG);
            let before = owned(&w.k);
            let b = buffers(Layout::TwoPages, false, 8);
            assert_eq!(recv(&w, nr, b), Err(SyscallError::PageFault.code()));
            assert_eq!(page(&w.k, RECEIVER, P + PG).expect("mapped").phys, frame);
            assert_eq!(owned(&w.k), before);
        }
    });
}

/// The capability cannot be made: no slot, or its source is gone. The message is consumed, as
/// ever, and the sender whose message moved up is woken, which it was not.
#[test]
fn a_failed_grant_does_not_strand_the_next_sender() {
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for v2 in [false, true] {
                for kind in [Grant, Call] {
                    for no_slot in [true, false] {
                        cases.push((nr, v2, kind, no_slot));
                    }
                }
            }
        }
        each(cases, |(nr, v2, kind, no_slot)| {
            let w = ipc_world(1);
            send(&w, S1, kind, &data(22, 16));
            send(&w, S2, Plain, &data(23, 16));
            assert!(parked(&w, S2));
            let b = buffers(Layout::TwoPages, v2, 16);
            let taken = no_slot.then(|| take(&w.k, Out::Slots, 0));
            if !no_slot {
                w.k.with(|s| {
                    s.with_ipc_state_mut(|ipc| {
                        // The envelope went with its owner.
                        for (i, e) in ipc.transfer_envelopes.iter_mut().enumerate() {
                            if e.take().is_some() {
                                ipc.transfer_envelope_generations[i] += 1;
                            }
                        }
                    })
                });
            }
            let got = recv(&w, nr, b);
            assert_eq!(
                got,
                if no_slot {
                    code(KernelError::CapabilityFull)
                } else {
                    Err(SyscallError::InvalidCapability.code())
                }
            );
            same_bytes(
                &window_of(&w.k, asid_of(&w.k, RECEIVER)),
                &untouched(),
                "the receiver",
            );
            no_envelope_of(&w, S1);
            assert_eq!(depth(&w), 1, "consumed, and the next one moved up");
            assert_eq!(status(&w.k, S2), Some(TaskStatus::Runnable), "woken");
            drop(taken);
            assert_reconciled(&w.k, &[]);
        });
    });
}

// ── 6. Arguments and deadline ────────────────────────────────────────────────────────────────

/// Each number reads its own slots: 3 and 4 are NR 2's metadata; NR 5 has its ticks in 3 and the
/// metadata in 4 and 5. A pointer without room for 40 bytes is no metadata buffer.
#[test]
fn each_number_reads_its_own_metadata_slots() {
    run(|| {
        let ptr = P + PG + 64;
        let m = P + 64;
        let cases: [(Syscall, [usize; 3], bool); 8] = [
            (Syscall::IpcRecv, [m, 40, 0], true),
            (Syscall::IpcRecv, [m, 39, 40], false),
            (Syscall::IpcRecv, [0, m, 40], false),
            (Syscall::IpcRecvTimeout, [0, m, 40], true),
            (Syscall::IpcRecvTimeout, [m, m, 40], true),
            (Syscall::IpcRecvTimeout, [m, 40, 0], false),
            (Syscall::IpcRecvTimeout, [0, m, 39], false),
            (Syscall::IpcRecvTimeout, [0, 0, 0], false),
        ];
        for (nr, [a3, a4, a5], v2) in cases {
            let w = ipc_world(4);
            let sent = send(&w, S1, Plain, &data(24, 12));
            let mut f = TrapFrame::new(nr as usize, [w.recv.0 as usize, ptr, 12, a3, a4, a5]);
            let r = crate::kernel::syscall_split::try_split_dispatch_into_frame(&w.k, CPU0, &mut f)
                .legacy()
                .expect("served");
            assert!(
                r.is_ok() && f.error_code().is_none(),
                "{nr:?} {a3:#x} {a4:#x} {a5}"
            );
            let b = Buf {
                ptr,
                len: 12,
                meta: v2.then_some(m),
            };
            let got = Ok((f.ret0(), f.ret1(), f.ret2()));
            delivered(&w, RECEIVER, b, got, &sent);
        }
    });
}

/// NR 5's deadline, read before the lock, is used up by an answer and kept for a wait.
#[test]
fn an_answer_uses_up_the_deadline() {
    use core::sync::atomic::Ordering::SeqCst;
    run(|| {
        let cell = &crate::kernel::scheduler::SPLIT_RECV_TIMEOUT_DEADLINE[0];
        for (messages, frames, left) in [(1, true, 0), (1, false, 0), (0, true, 777)] {
            let w = ipc_world(4);
            for _ in 0..messages {
                send(&w, S1, Plain, &data(25, 12));
            }
            fork_sharing(&w, &ALL);
            let taken = (!frames).then(|| take(&w.k, Out::Frames, 0));
            cell.store(777, SeqCst);
            let mut f = frame(Nr::Timed, w.recv, buffers(Layout::TwoPages, true, 12));
            let r =
                w.k.try_split_ipc_recv_timeout_immediate_into_frame(CPU0, &mut f)
                    .into_legacy_option();
            assert_eq!(
                r.is_some(),
                messages == 1,
                "an empty timed receive goes on to wait"
            );
            if messages == 1 {
                assert_eq!(r.expect("answered").is_ok(), frames);
            }
            assert_eq!(cell.swap(0, SeqCst), left);
            assert_eq!(depth(&w), usize::from(messages == 1 && !frames));
            drop(taken);
        }
    });
}

// ── 7. When a message is kept, and when it is not (VM-COPYOUT2A) ─────────────────────────────

/// What one receive did to the endpoint of a world whose sender S2 waits behind the first message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct After {
    got: Got,
    queued: usize,
    /// S2 can run again: its message moved up.
    woken: bool,
}

/// The first message stays and nobody is woken.
const KEPT: (usize, bool) = (1, false);
/// It is gone, and S2's is in the queue.
const CONSUMED: (usize, bool) = (1, true);

fn after(w: &Ipc, got: Got) -> After {
    After {
        got,
        queued: depth(w),
        woken: status(&w.k, S2) == Some(TaskStatus::Runnable),
    }
}

fn full(end: (usize, bool)) -> After {
    After {
        got: code(KernelError::CapabilityFull),
        queued: end.0,
        woken: end.1,
    }
}

fn links(k: &K) -> usize {
    k.with_capability_state_split_mut(|c| {
        kernel_ref(&c.delegated_capability_links)
            .iter()
            .flatten()
            .count()
    })
}

/// Fill the table of delegation links as applications would: S1 grants its capability again and
/// again with NR 1, and receivers with memory and capabilities of their own take it with NR 5, until
/// one of them has a free slot and gets no capability all the same. Returns them.
fn fill_links(w: &Ipc) -> Vec<u64> {
    const BUF: usize = 0x3000;
    let max = super::max_delegated_capability_links();
    let mut receivers = Vec::new();
    w.k.with(|s| assert_eq!(s.block_current_on_cpu(CPU3), Some(OTHER)));
    for tid in 40.. {
        let cap = w.k.with(|s| {
            s.register_task_with_class(tid, TaskClass::App)
                .expect("receiver");
            let (own, map_cap) = s.create_user_address_space().expect("asid");
            s.bind_task_asid(tid, own).expect("bind");
            s.map_user_page(
                map_cap,
                VirtAddr(BUF as u64),
                Mapping {
                    phys: PhysAddr(0x9000),
                    flags: PageFlags::USER_RW,
                },
            )
            .expect("map");
            let cap = s
                .grant_capability_task_to_task(0, w.recv, tid)
                .expect("a link is left for it");
            s.enqueue_on_cpu(CPU3, tid).expect("enqueue");
            assert_eq!(s.dispatch_next_on_cpu(CPU3), Some(tid));
            cap
        });
        receivers.push(tid);
        let b = Buf {
            ptr: BUF,
            len: 8,
            meta: None,
        };
        let slots = |k: &K| {
            let cnode = k.task_cnode_split(tid).expect("cnode");
            k.with_capability_state_split_mut(|c| {
                let space = c.cnode_spaces.iter().flatten().find(|sp| sp.id == cnode);
                let space = kernel_ref(&space.expect("space").cspace);
                space.capacity() - space.occupied_slots()
            })
        };
        while slots(&w.k) > 1 && links(&w.k) < max {
            send(w, S1, Grant, &[1]);
            recv_on(&w.k, CPU3, Nr::Probe, cap, b).expect("a slot and a link are left");
        }
        if links(&w.k) == max {
            // The real refusal, with a slot to spare.
            assert!(slots(&w.k) >= 1);
            send(w, S1, Grant, &[1]);
            assert_eq!(
                recv_on(&w.k, CPU3, Nr::Probe, cap, b),
                code(KernelError::CapabilityFull)
            );
            w.k.with(|s| assert_eq!(s.block_current_on_cpu(CPU3), Some(tid)));
            return receivers;
        }
        w.k.with(|s| assert_eq!(s.block_current_on_cpu(CPU3), Some(tid)));
    }
    unreachable!()
}

/// The table of delegation links is full, by real grants, and slots are free. The capability of
/// this message cannot be made, and that has nothing to do with the receiver's pages: the message
/// ends on the first call and the next sender goes on, shared pages or not. When a receiver has
/// exited, its links are free and a grant arrives again.
#[test]
fn a_full_link_table_ends_the_message_on_the_first_call() {
    run(|| {
        let mut cases = Vec::new();
        for shared in [false, true] {
            for (nr, v2) in [
                (Nr::Two, false),
                (Nr::Two, true),
                (Nr::Probe, true),
                (Nr::Timed, true),
            ] {
                cases.push((nr, v2, shared));
            }
        }
        each(cases, |(nr, v2, shared)| {
            let w = ipc_world(1);
            fork_sharing(&w, if shared { &[P] } else { &[] });
            let receivers = fill_links(&w);
            send(&w, S1, Grant, &data(26, 40));
            let next = send(&w, S2, Plain, &data(27, 40));
            assert!(parked(&w, S2));
            let (refs, slots, max) = (grant_refs(&w), left(&w.k)[2], links(&w.k));
            assert!(slots > 2, "slots are not what is missing");
            let b = buffers(Layout::OnePage, v2, 40);
            let first = after(&w, recv(&w, nr, b));
            std::eprintln!(
                "LINKS full={max} receivers={} shared={shared} {nr:?} v2={v2} first={first:?}",
                receivers.len()
            );
            if first.woken {
                no_envelope_of(&w, S1);
            } else {
                let second = after(&w, recv(&w, nr, b));
                std::eprintln!("LINKS shared={shared} {nr:?} v2={v2} second={second:?}");
            }
            assert_eq!(first, full(CONSUMED));
            assert_eq!(grant_refs(&w), refs, "what was granted");
            assert_eq!(links(&w.k), max);
            assert_eq!(
                left(&w.k)[2],
                slots - usize::from(shared),
                "one private page"
            );
            same_bytes(
                &window_of(&w.k, asid_of(&w.k, RECEIVER)),
                &untouched(),
                "the receiver",
            );
            delivered(&w, RECEIVER, b, recv(&w, nr, b), &next);
            for tid in receivers {
                end_child(&w.k, tid);
            }
            let sent = send(&w, S1, Grant, &data(28, 40));
            let over = window_of(&w.k, asid_of(&w.k, RECEIVER));
            delivered_over(&w, RECEIVER, b, recv(&w, nr, b), &sent, over);
            assert_owned(&w.k, 0, &[], "after the receivers");
        });
    });
}

/// The slot for the message's capability goes while the pages are prepared, in the order of the
/// cases. As long as a page has to be made private, a missing slot keeps the message. So does a slot that
/// this call's own page took. The next call, whose pages can be written, is an ordinary one with a
/// full table: it costs the message, like any other. The error is the same in both.
#[test]
fn a_slot_that_goes_during_the_call() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum When {
        /// Two are free and one page is shared: one goes between the look and the page.
        BetweenLookAndPage,
        /// All go when the only page has got its own.
        AfterThePage,
        /// Three are free and two pages are shared: one goes before the first page.
        BeforeTheSecond,
    }
    use When::{AfterThePage, BeforeTheSecond, BetweenLookAndPage};
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for v2 in [false, true] {
                for kind in [Grant, Call] {
                    for when in [BetweenLookAndPage, AfterThePage, BeforeTheSecond] {
                        for returns in [false, true] {
                            cases.push((nr, v2, kind, when, returns));
                        }
                    }
                }
            }
        }
        each(cases, |(nr, v2, kind, when, returns)| {
            let w = ipc_world(1);
            let sent = send(&w, S1, kind, &data(13, 40));
            let next = send(&w, S2, Plain, &data(14, 40));
            assert!(parked(&w, S2));
            let two = when == BeforeTheSecond;
            let layout = match (two, v2) {
                (false, _) => Layout::OnePage,
                (true, true) => Layout::TwoPages,
                (true, false) => Layout::PayloadCrosses,
            };
            let b = buffers(layout, v2, 40);
            fork_sharing(&w, &ALL);
            let pages = {
                let mut all = pages(b.ptr, 40);
                all.extend(b.meta.into_iter().flat_map(|m| pages(m, 40)));
                all.sort();
                all.dedup();
                all
            };
            assert_eq!(pages.len(), 1 + usize::from(two));
            let free = 2 + usize::from(two);
            let mut held = take(&w.k, Out::Slots, free);
            assert_eq!(left(&w.k)[2], free);
            let state = ipc_state(&w);
            let more = Rc::new(RefCell::new(None));
            let slot = more.clone();
            let at = if when == AfterThePage {
                Step::Installed
            } else {
                Step::BeforeInstall
            };
            let (got, _) = recv_with(
                &w,
                nr,
                b,
                once(at, move |k| {
                    let leave = left(k)[2] - 1;
                    *slot.borrow_mut() = Some(take(k, Out::Slots, leave));
                }),
            );
            assert_eq!(after(&w, got), full(KEPT));
            assert_eq!(ipc_state(&w), state, "messages, senders and records");
            let shared = pages.iter().filter(|p| cow(&w.k, RECEIVER, **p)).count();
            assert_eq!(shared, usize::from(two), "the first page is private");
            assert_eq!(left(&w.k)[2], usize::from(two));
            if two {
                // One slot, one page to go: it stays like this.
                for _ in 0..3 {
                    assert_eq!(after(&w, recv(&w, nr, b)), full(KEPT));
                    assert_eq!(ipc_state(&w), state);
                }
            }
            if returns {
                held.give(1 + usize::from(two));
                delivered(&w, RECEIVER, b, recv(&w, nr, b), &sent);
                assert_eq!(status(&w.k, S2), Some(TaskStatus::Runnable));
                drop((held, more.borrow_mut().take()));
                assert_owned(&w.k, 0, &[], "after");
            } else if !two {
                let slots = left(&w.k)[2];
                assert_eq!(after(&w, recv(&w, nr, b)), full(CONSUMED));
                no_envelope_of(&w, S1);
                assert_eq!(left(&w.k)[2], slots);
                delivered(&w, RECEIVER, b, recv(&w, nr, b), &next);
                drop((held, more.borrow_mut().take()));
                assert_reconciled(&w.k, &[]);
            }
        });
    });
}

/// The control: the same full table and a page that can be written. The first call costs the message.
#[test]
fn a_full_table_and_a_writable_page_cost_the_message() {
    run(|| {
        for nr in NRS {
            for v2 in [false, true] {
                for kind in [Grant, Call] {
                    for shared in [false, true] {
                        let w = ipc_world(1);
                        send(&w, S1, kind, &data(13, 40));
                        let next = send(&w, S2, Plain, &data(14, 40));
                        let b = buffers(Layout::OnePage, v2, 40);
                        fork_sharing(&w, if shared { &ALL } else { &ALL[2..] });
                        let held = take(&w.k, Out::Slots, 0);
                        let end = if shared { KEPT } else { CONSUMED };
                        assert_eq!(after(&w, recv(&w, nr, b)), full(end), "shared {shared}");
                        if !shared {
                            delivered(&w, RECEIVER, b, recv(&w, nr, b), &next);
                        }
                        drop(held);
                    }
                }
            }
        }
    });
}

/// The private copy ends without a page of this call's own, because a sibling stored to the page
/// first, and then no slot is free. Nothing this call did is missing: the message ends as with a page
/// that was writable all the time.
#[test]
fn a_copy_that_installed_nothing_keeps_nothing() {
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for v2 in [false, true] {
                for kind in [Grant, Call] {
                    cases.push((nr, v2, kind));
                }
            }
        }
        each(cases, |(nr, v2, kind)| {
            let w = ipc_world(1);
            send(&w, S1, kind, &data(13, 40));
            let next = send(&w, S2, Plain, &data(14, 40));
            let b = buffers(Layout::OnePage, v2, 40);
            fork_sharing(&w, &[P]);
            let held = Rc::new(RefCell::new(None));
            let slot = held.clone();
            let (got, steps) = recv_with(
                &w,
                nr,
                b,
                once(Step::BeforeInstall, move |k| {
                    make_private(k, P);
                    *slot.borrow_mut() = Some(take(k, Out::Slots, 0));
                }),
            );
            assert!(!steps.contains(&Step::Installed), "{steps:?}");
            assert_eq!(after(&w, got), full(CONSUMED));
            no_envelope_of(&w, S1);
            delivered(&w, RECEIVER, b, recv(&w, nr, b), &next);
            drop(held.borrow_mut().take());
            assert_reconciled(&w.k, &[]);
        });
    });
}

/// While the first receiver prepares a page for message A, another thread takes A and B is next.
/// B is judged by itself: it arrives if there is a slot. If there is none, it stays only if this
/// call's own page has the slot, whoever the page was prepared for. A and B may hold the same bytes.
#[test]
fn the_next_message_is_judged_by_itself() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Page {
        /// This call's copy is installed.
        Own,
        /// A sibling's store was first.
        Siblings,
    }
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for page in [Page::Own, Page::Siblings] {
                for first in [Plain, Grant] {
                    for second in [Grant, Plain] {
                        for room in [false, true] {
                            cases.push((nr, page, first, second, room));
                        }
                    }
                }
            }
        }
        each(cases, |(nr, by, first, second, room)| {
            let w = ipc_world(4);
            // An ordinary message has its opcode in the metadata only with a capability, so the
            // bytes are the same for all kinds.
            let same = data(29, 40);
            let a = send(&w, S1, first, &same);
            let z = send(&w, S2, second, &same);
            let b = buffers(Layout::OnePage, true, 40);
            fork_sharing(&w, &[P]);
            let recv_cap = w.recv;
            let held = Rc::new(RefCell::new(None));
            let theirs = Rc::new(Cell::new(None));
            let (slot, took) = (held.clone(), theirs.clone());
            // The one step where both can still win.
            let act = move |k: &K| {
                let to = Buf {
                    ptr: OTHER_BUF,
                    len: 64,
                    meta: None,
                };
                if by == Page::Siblings {
                    make_private(k, P);
                }
                make_private(k, OTHER_BUF);
                took.set(Some(recv_on(k, CPU3, Nr::Probe, recv_cap, to)));
                // One for the page, if it is still to come, and one for B if it is to arrive.
                let leave = usize::from(by == Page::Own) + usize::from(room);
                *slot.borrow_mut() = Some(take(k, Out::Slots, leave));
            };
            let (got, steps) = recv_with(&w, nr, b, once(Step::BeforeInstall, act));
            assert_eq!(steps.contains(&Step::Installed), by == Page::Own);
            let theirs = theirs.get().expect("it ran").expect("A");
            assert_eq!(
                (theirs.0, theirs.1),
                (a.from as usize, 40),
                "A went to them"
            );
            no_envelope_of(&w, a.from);
            if second == Plain || room {
                delivered(&w, RECEIVER, b, got, &z);
                assert_eq!(depth(&w), 0);
            } else {
                assert_eq!(got, code(KernelError::CapabilityFull));
                let kept = by == Page::Own;
                assert_eq!(
                    depth(&w),
                    usize::from(kept),
                    "kept only for this call's own page"
                );
                same_bytes(
                    &window_of(&w.k, asid_of(&w.k, RECEIVER)),
                    &untouched(),
                    "the receiver",
                );
                if !kept {
                    no_envelope_of(&w, z.from);
                }
            }
            drop(held.borrow_mut().take());
            if depth(&w) == 1 {
                delivered(&w, RECEIVER, b, recv(&w, nr, b), &z);
            }
            assert_eq!(recv(&w, Nr::Probe, b), Err(SyscallError::WouldBlock.code()));
            assert_owned(&w.k, 0, &[], "after both");
        });
    });
}

/// Every CPU answers before the copy, and one does not answer after the page is installed. The
/// call fails, the message stays, and the old frame is held. The page can be written now, so the next
/// call delivers although that CPU still has not answered: it may go on reading the old frame, which
/// keeps its old bytes and is given to nobody, for good. No request is made again.
#[test]
fn an_unanswered_invalidation_after_the_page_keeps_the_message_and_the_old_frame() {
    run(|| {
        let mut cases = Vec::new();
        for nr in NRS {
            for v2 in [false, true] {
                for kind in [Plain, Grant, Call] {
                    for page in [0, 1] {
                        cases.push((nr, v2, kind, page));
                    }
                }
            }
        }
        each(cases, |(nr, v2, kind, page)| {
            let w = ipc_world(1);
            let sent = send(&w, S1, kind, &data(12, 80));
            send(&w, S2, Plain, &data(14, 40));
            assert!(parked(&w, S2));
            let b = buffers(Layout::PayloadCrosses, v2, 80);
            // One page, or two of which the second is the one that fails.
            let shared: &[usize] = if page == 0 {
                &[P + PG]
            } else {
                &[P + PG, P + 2 * PG]
            };
            let child = fork_sharing(&w, shared);
            let failing = shared[page];
            let frame = assert_shared(&w.k, RECEIVER, failing);
            let (state, before) = (ipc_state(&w), owned(&w.k));
            let asked = Rc::new(RefCell::new(Vec::new()));
            let log = asked.clone();
            // Two requests a page: before the copy, and after the page is there.
            let deny = 2 * page + 1;
            cow_hook::answer_with(Some(Rc::new(move |_, _, va| {
                let mut log = log.borrow_mut();
                log.push(va as usize);
                log.len() - 1 < deny
            })));
            let (got, _) = recv_with(&w, nr, b, |_, _| {});
            let want: Vec<usize> = shared[..=page].iter().flat_map(|p| [*p, *p]).collect();
            assert_eq!(*asked.borrow(), want, "who was asked about what");
            assert_eq!(got, code(KernelError::WouldBlock));
            assert_eq!(ipc_state(&w), state, "messages, senders and records");
            same_bytes(
                &window_of(&w.k, asid_of(&w.k, RECEIVER)),
                &untouched(),
                "the receiver",
            );
            assert_private(&w.k, RECEIVER, failing, frame);
            assert_eq!(owned(&w.k), before.plus(page + 1));
            assert_reconciled(&w.k, &[(frame, 1)]);
            // The same call at once. Nobody has answered since.
            delivered(&w, RECEIVER, b, recv(&w, nr, b), &sent);
            assert_eq!(*asked.borrow(), want, "nothing was asked again");
            assert_eq!(status(&w.k, S2), Some(TaskStatus::Runnable));
            // What that CPU can still read: this space's bytes in the old frame.
            let asid = asid_of(&w.k, RECEIVER);
            let stale = w.k.with_memory_split_mut(|m| {
                (0..PG)
                    .map(|i| m.user_memory.get(&(asid.0, frame.0 + i as u64)).copied())
                    .collect::<Vec<_>>()
            });
            assert!(
                (0..PG).all(|i| stale[i].is_none_or(|b| b == old(failing + i))),
                "the old frame has the old bytes"
            );
            every_cpu_answers();
            end_child(&w.k, child);
            assert_reconciled(&w.k, &[(frame, 1)]);
            let all = take(&w.k, Out::Frames, 0);
            assert!(!all.frames.contains(&frame.0), "it is not used again");
        });
    });
}

/// A failed preparation answers what an empty endpoint answers when another CPU is the reason. The
/// number does not say which it was; the queue does.
#[test]
fn would_block_does_not_mean_empty() {
    run(|| {
        for nr in NRS {
            for v2 in [false, true] {
                let w = ipc_world(1);
                let sent = send(&w, S1, Plain, &data(12, 80));
                fork_sharing(&w, &ALL);
                let b = buffers(Layout::BothCross, v2, 80);
                cow_hook::answer_with(Some(Rc::new(|_, _, _| false)));
                let refused = recv(&w, nr, b);
                assert_eq!(
                    (refused, depth(&w)),
                    (Err(SyscallError::WouldBlock.code()), 1)
                );
                every_cpu_answers();
                delivered(&w, RECEIVER, b, recv(&w, nr, b), &sent);
                assert_eq!(
                    (recv(&w, nr, b), depth(&w)),
                    (refused, 0),
                    "the same answer"
                );
            }
        }
    });
}
