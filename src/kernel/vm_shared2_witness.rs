// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! VM-SHARED2 — the kernel half of the live fork-exclusion witness (`vm-shared2-witness`, default
//! off, never shipped).
//!
//! It decides nothing about a mapping, a capability or a transfer. It does nine things. Five are for init's
//! cell (`init/vm_shared2_witness.rs`), each asked for by a `CapRelinquish` of a capability value
//! that names nothing ([`MAGIC`]) and is refused like any other, and four of its own accord:
//!
//! * **print** the objects, frames, CNodes and tasks (`ledger`), and one process's view of
//!   excluded memory: every page of its address space and every slot of its CNode, compared with
//!   the live excluded objects by identity (`view`);
//! * **place** the next fork child or thread of init on a named CPU, and give the backend — the one
//!   child init asks it for — the RECEIVE right to the backend's endpoint, which init itself never
//!   holds, so that nothing pending there is something a child of init could receive;
//! * **hold** the next fork of init, with no lock held, until a sibling thread on ANOTHER CPU has
//!   registered an excluded object and released it again, one it began to make after the fork was
//!   held, which in the cell encloses a whole
//!   ring submission, completion and check. The hold ends on that event, never on elapsed time; its
//!   time bound only turns a missing event into a reported failure;
//! * **fail** one named step of the next fork: the shootdown's answer (the invalidation itself is
//!   done), the reservation's commit, or the child's enqueue;
//! * **account for** every process teardown since checkpoint 0 (VM-REAP1): what the slots of the
//!   detached space name, in slot order, and what each of those objects counted before and after
//!   the settlement. A process that asked for it ([`TRACED`]) is listed object by object;
//! * **report** every NR 18 whose pointer lies in the two pages init names (VM-COPYOUT1): the state
//!   of both pages before and after it, its raw result, and the hold it ran in. Each private copy a
//!   clock call makes, and each clock call that is refused, is reported wherever it happens;
//! * **report** every store fault on two pages init names (VM-COW-ORDER1): the invalidation before
//!   its copy, its outcome and the hold it ran in. For one named thread it also keeps the finished
//!   copy in hand, with no lock held, until another CPU says it has stored to the page;
//! * **report** every NR 2 and NR 5 whose payload pointer lies in the two pages init names
//!   (VM-COPYOUT2): its arguments, what the immediate lane answered, both pages before and after it,
//!   and the hold it ran in. Each private copy a receive makes is reported wherever it happens;
//! * **report** the receives one named thread sleeps in with its output in those pages (VM-COPYOUT3):
//!   the waiter record's publication, whether the thread is asleep and on no CPU, and the delivery:
//!   who made it, on which CPU, for which wait, and both pages before and after it.

use crate::kernel::boot::KernelError;
use crate::kernel::capabilities::CapObject;
use crate::kernel::scheduler::CpuId;
use crate::kernel::vm::{ForkPolicy, PAGE_SIZE};
use crate::runtime::SharedKernel;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

/// The slot-5 selector of init's cell (low 32 bits; the high half carries an endpoint capability).
pub(crate) const SELECTOR: u64 = 32;
const MAGIC: u64 = 0x5653;
const INIT_TID: u64 = 1;
/// How long a hold may wait for its event before it reports that the event did not come.
const HOLD_BOUND_NS: u64 = 60_000_000_000;

/// The point of a fork at which it is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Phase {
    BeforeClone = 1,
    AfterClone = 2,
    BeforePublish = 3,
    /// The parent's pages are write-protected and shared, and no CPU has been told.
    Protected = 4,
}
/// In a hold command: the hold ends with a clock call on another CPU, not with a registration.
const ENDS_WITH_CLOCK: u32 = 0x10;
/// In a hold command: the hold ends when a thread on another CPU says so (command 12).
const ENDS_WITH_COMMAND: u32 = 0x20;
/// As [`ENDS_WITH_COMMAND`], and reported as the hold of a receive case.
const ENDS_WITH_RECEIVE: u32 = 0x40;
/// How long a copy may be kept in hand before the missing store is reported.
const LINGER_BOUND_NS: u64 = 5_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Fault {
    Shootdown = 1,
    Reservation = 2,
    Enqueue = 3,
}

const NONE: u32 = 0;
/// CPU + 1.
static HOME: AtomicU32 = AtomicU32::new(NONE);
/// The backend's endpoint (index, generation), and whether the next child is the backend.
static BACKEND_EP: [AtomicU64; 2] = [const { AtomicU64::new(u64::MAX) }; 2];
static BACKEND: AtomicU32 = AtomicU32::new(NONE);
/// The backend's TID and its capability for that endpoint.
static BACKEND_CAP: [AtomicU64; 2] = [const { AtomicU64::new(u64::MAX) }; 2];
static LAST_STATE: AtomicU64 = AtomicU64::new(u64::MAX);
/// The highest object id at checkpoint 0: later checkpoints list what came after it.
static MARK: AtomicU64 = AtomicU64::new(u64::MAX);
static HOLD_AT: AtomicU32 = AtomicU32::new(NONE);
static FAULT: AtomicU32 = AtomicU32::new(NONE);
static NEXT_HOLD: AtomicU32 = AtomicU32::new(1);
/// The CNode whose teardown is listed object by object.
static TRACED: AtomicU64 = AtomicU64::new(u64::MAX);
/// The open hold's id, its CPU + 1, whether another CPU has finished a registration inside it, and
/// the registration after that. The first may have begun before the hold opened. The sibling is one
/// thread, so its next one begins inside.
static OPEN: AtomicU32 = AtomicU32::new(NONE);
static OPEN_CPU: AtomicU32 = AtomicU32::new(NONE);
static SEEN_FIRST: AtomicU32 = AtomicU32::new(NONE);
static SEEN_CAP: AtomicU64 = AtomicU64::new(0);
static SEEN_CPU: AtomicU32 = AtomicU32::new(NONE);
static SEEN_RELEASE: AtomicU32 = AtomicU32::new(NONE);
/// The two pages whose clock calls are reported, and whether one has ended inside the open hold.
static WATCHED: AtomicU64 = AtomicU64::new(0);
static CLOCK_SEEN: AtomicU32 = AtomicU32::new(NONE);
/// The CPU + 1 that ended the open hold by command.
static ENDED_BY: AtomicU32 = AtomicU32::new(NONE);
/// The two pages whose store faults are reported; the thread whose next copy of one is kept in
/// hand; whether it is in hand now; and the CPU + 1 that has stored to the page since.
static STORES: AtomicU64 = AtomicU64::new(0);
static LINGER: AtomicU64 = AtomicU64::new(0);
static IN_HAND: AtomicU32 = AtomicU32::new(NONE);
static STORED: AtomicU32 = AtomicU32::new(NONE);
/// VM-COPYOUT3: the thread whose sleeping receives are reported, the two pages they write to, and
/// the last one it published: address space, wait generation and endpoint.
static SLEEPER: AtomicU64 = AtomicU64::new(0);
static SLEEPER_PAGES: AtomicU64 = AtomicU64::new(0);
static SLEEPS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The fork in progress on each CPU: its parent's TID, so a spawn on the same CPU is not taken
/// for it.
static FORKING: [AtomicU64; crate::kernel::scheduler::MAX_CPUS] =
    [const { AtomicU64::new(0) }; crate::kernel::scheduler::MAX_CPUS];

fn now() -> u64 {
    crate::kernel::timekeeping::monotonic_ns().unwrap_or(0)
}

/// NR 22, before the ordinary (refusing) path: run the witness command `cap` encodes, if it does.
/// `true` answers a question with yes, which the caller sees as success; everything else goes on to
/// the ordinary refusal.
pub(crate) fn command(shared: &SharedKernel, cpu: CpuId, tid: u64, cap: u64) -> bool {
    if cap >> 48 != MAGIC {
        return false;
    }
    let (op, sub, arg) = (
        (cap >> 40) as u8,
        (cap >> 32) as u8 as u32,
        cap as u32 as u64,
    );
    match op {
        1 => ledger(shared, cpu, tid, sub),
        2 => view(shared, sub, arg),
        3 if tid == INIT_TID => HOME.store(arg as u32 + 1, SeqCst),
        4 if tid == INIT_TID => HOLD_AT.store(arg as u32, SeqCst),
        5 if tid == INIT_TID => FAULT.store(arg as u32, SeqCst),
        6 if tid == INIT_TID => BACKEND.store(1, SeqCst),
        // The backend: is `arg` my endpoint?
        7 => return BACKEND_CAP[0].load(SeqCst) == tid && BACKEND_CAP[1].load(SeqCst) == arg,
        // The caller's own teardown, which follows, is to be listed.
        9 => TRACED.store(
            shared
                .task_cnode_split(tid)
                .map_or(u64::MAX, |cnode| cnode.0),
            SeqCst,
        ),
        // Is everything the ledger counts as it was at the last call?
        8 if tid == INIT_TID => {
            let (list, free) = objects(shared);
            let used: usize = shared
                .cnode_capacity_breakdown_split()
                .iter()
                .map(|(_, _, used)| used)
                .sum();
            let state = (list.len() as u64) << 48 | (used as u64) << 32 | free as u64;
            return LAST_STATE.swap(state, SeqCst) == state;
        }
        10 if tid == INIT_TID => WATCHED.store(arg, SeqCst),
        // Is a fork held now?
        11 => return OPEN.load(SeqCst) != NONE,
        12 => ENDED_BY.store(cpu.0 as u32 + 1, SeqCst),
        13 => page_report(shared, cpu, tid, sub),
        14 => LINGER.store(tid, SeqCst),
        15 => return IN_HAND.load(SeqCst) != NONE,
        16 => STORED.store(cpu.0 as u32 + 1, SeqCst),
        // Are there three CPUs that run threads?
        17 => {
            let domain = shared.sched_domain();
            return (domain.topo().online() & !domain.topo().wake_only()).count_ones() >= 3;
        }
        18 if tid == INIT_TID => STORES.store(arg, SeqCst),
        // The caller's next sleeping receive into the pages at `arg` is to be reported (0: none).
        19 => {
            SLEEPS[1].store(0, SeqCst);
            SLEEPER_PAGES.store(arg, SeqCst);
            SLEEPER.store(if arg == 0 { 0 } else { tid }, SeqCst);
        }
        // Is that thread asleep in it, and on no CPU?
        20 => return asleep(shared, cpu, sub),
        _ => crate::yarm_log!("VS2_COMMAND_UNKNOWN tid={} op={} arg={}", tid, op, arg),
    }
    false
}

/// A fork of `parent` starts on `cpu`.
pub(crate) fn fork_begins(shared: &SharedKernel, cpu: CpuId, parent: u64) {
    if let Some(slot) = FORKING.get(cpu.0 as usize) {
        slot.store(parent, SeqCst);
    }
    hold(shared, cpu, parent, Phase::BeforeClone);
}

/// Hold this fork here if init asked for it. No lock is held.
pub(crate) fn hold(_shared: &SharedKernel, cpu: CpuId, parent: u64, phase: Phase) {
    let asked = HOLD_AT.load(SeqCst);
    let clock = asked & ENDS_WITH_CLOCK != 0;
    let receive = asked & ENDS_WITH_RECEIVE != 0;
    let order = receive || asked & ENDS_WITH_COMMAND != 0;
    if parent != INIT_TID
        || asked & !(ENDS_WITH_CLOCK | ENDS_WITH_COMMAND | ENDS_WITH_RECEIVE) != phase as u32
        || HOLD_AT
            .compare_exchange(asked, NONE, SeqCst, SeqCst)
            .is_err()
    {
        return;
    }
    let ended = match (clock, order) {
        (true, _) => &CLOCK_SEEN,
        (_, true) => &ENDED_BY,
        _ => &SEEN_RELEASE,
    };
    let id = NEXT_HOLD.fetch_add(1, SeqCst);
    SEEN_FIRST.store(NONE, SeqCst);
    SEEN_CAP.store(0, SeqCst);
    SEEN_CPU.store(NONE, SeqCst);
    SEEN_RELEASE.store(NONE, SeqCst);
    CLOCK_SEEN.store(NONE, SeqCst);
    ENDED_BY.store(NONE, SeqCst);
    OPEN_CPU.store(cpu.0 as u32 + 1, SeqCst);
    let opened = now();
    OPEN.store(id, SeqCst);
    while ended.load(SeqCst) == NONE && now().saturating_sub(opened) < HOLD_BOUND_NS {
        // The sibling's release waits for this CPU to drop its translation, and this CPU has
        // interrupts masked: answer from here, as a CPU waiting in a shootdown of its own does.
        #[cfg(target_arch = "x86_64")]
        let _ = crate::arch::x86_64::percpu::service_own_tlb_request(cpu);
        core::hint::spin_loop();
    }
    OPEN.store(NONE, SeqCst);
    let closed = now();
    if clock || order {
        crate::yarm_log!(
            "{} id={} phase={:?} cpu={} parent={} open_ns={} close_ns={} end={} sibling_cpu={}",
            if clock {
                "VS2_CLOCK_HOLD"
            } else if receive {
                "VS2_RECV_HOLD"
            } else {
                "VS2_ORDER_HOLD"
            },
            id,
            phase,
            cpu.0,
            parent,
            opened,
            closed,
            if ended.load(SeqCst) != NONE {
                "observed"
            } else {
                "bound"
            },
            i64::from(ended.load(SeqCst)) - 1
        );
        return;
    }
    crate::yarm_log!(
        "VS2_HOLD id={} phase={:?} cpu={} parent={} open_ns={} close_ns={} end={} sibling_cpu={} sibling_cap={}",
        id,
        phase,
        cpu.0,
        parent,
        opened,
        closed,
        if SEEN_RELEASE.load(SeqCst) != NONE {
            "observed"
        } else {
            "bound"
        },
        i64::from(SEEN_CPU.load(SeqCst)) - 1,
        SEEN_CAP.load(SeqCst)
    );
}

/// NR 13 created an object for a thread on `cpu` and returned `cap`.
pub(crate) fn registered(cpu: CpuId, cap: u64) {
    if OPEN.load(SeqCst) != NONE
        && OPEN_CPU.load(SeqCst) != cpu.0 as u32 + 1
        && SEEN_FIRST.swap(1, SeqCst) != NONE
        && SEEN_CAP.compare_exchange(0, cap, SeqCst, SeqCst).is_ok()
    {
        SEEN_CPU.store(cpu.0 as u32 + 1, SeqCst);
    }
}

/// NR 4 released `cap` for a thread on `cpu`.
pub(crate) fn released(cpu: CpuId, cap: u64) {
    if OPEN.load(SeqCst) != NONE
        && SEEN_CPU.load(SeqCst) == cpu.0 as u32 + 1
        && SEEN_CAP.load(SeqCst) == cap
    {
        SEEN_RELEASE.store(1, SeqCst);
    }
}

/// A page as its owner's address space has it: writable, copy-on-write, frame.
type PageState = (bool, bool, u64);

/// One reported clock call.
pub(crate) struct ClockCall {
    asid: Option<crate::kernel::vm::Asid>,
    ptr: u64,
    clock: usize,
    began: u64,
    hold: u32,
    pages: [PageState; 2],
}

fn watched_pages(shared: &SharedKernel, asid: Option<crate::kernel::vm::Asid>) -> [PageState; 2] {
    pages_at(shared, asid, WATCHED.load(SeqCst))
}

fn pages_at(
    shared: &SharedKernel,
    asid: Option<crate::kernel::vm::Asid>,
    base: u64,
) -> [PageState; 2] {
    shared.with_vm_then_memory_split_mut(|vm, memory| {
        core::array::from_fn(|n| {
            let page = crate::kernel::vm::VirtAddr(base + (n * PAGE_SIZE) as u64);
            let state = asid.and_then(|asid| {
                let mapping = vm.get(asid)?.resolve(page)?;
                let cow = crate::kernel::boot::cow_clone::is_cow_page_locked(memory, asid, page);
                Some((mapping.flags.write, cow, mapping.phys.0))
            });
            state.unwrap_or((false, false, 0))
        })
    })
}

/// An NR 18 has entered and done nothing yet.
pub(crate) fn clock_begins(
    shared: &SharedKernel,
    tid: u64,
    clock: usize,
    ptr: usize,
) -> Option<ClockCall> {
    let (base, ptr) = (WATCHED.load(SeqCst), ptr as u64);
    if base == 0 || ptr < base || ptr >= base + 2 * PAGE_SIZE as u64 {
        return None;
    }
    let asid = shared.task_asid_option_split_read(tid);
    Some(ClockCall {
        asid,
        ptr,
        clock,
        began: now(),
        hold: OPEN.load(SeqCst),
        pages: watched_pages(shared, asid),
    })
}

/// It is about to return `result`.
pub(crate) fn clock_ended(
    shared: &SharedKernel,
    cpu: CpuId,
    tid: u64,
    call: Option<ClockCall>,
    result: &Result<(), crate::kernel::syscall::SyscallError>,
) {
    if let Err(e) = result {
        crate::yarm_log!("VS2_CLOCK_REFUSED tid={} cpu={} err={:?}", tid, cpu.0, e);
    }
    let Some(call) = call else {
        return;
    };
    let ended = now();
    let [a, b] = call.pages;
    let [c, d] = watched_pages(shared, call.asid);
    let show = |p: PageState| (u8::from(p.0), u8::from(p.1), p.2);
    let (a, b, c, d) = (show(a), show(b), show(c), show(d));
    crate::yarm_log!(
        "VS2_CLOCK tid={} cpu={} asid={} clock={} ptr=0x{:x} hold={} begin_ns={} end_ns={} before={}/{}/{:x},{}/{}/{:x} after={}/{}/{:x},{}/{}/{:x} result={}",
        tid,
        cpu.0,
        call.asid.map_or(0, |asid| asid.0),
        call.clock,
        call.ptr,
        call.hold,
        call.began,
        ended,
        a.0,
        a.1,
        a.2,
        b.0,
        b.1,
        b.2,
        c.0,
        c.1,
        c.2,
        d.0,
        d.1,
        d.2,
        if result.is_ok() { "ok" } else { "refused" }
    );
    if call.hold != NONE
        && OPEN.load(SeqCst) == call.hold
        && OPEN_CPU.load(SeqCst) != cpu.0 as u32 + 1
    {
        CLOCK_SEEN.store(cpu.0 as u32 + 1, SeqCst);
    }
}

/// One reported receive.
pub(crate) struct ReceiveCall {
    tid: u64,
    asid: Option<crate::kernel::vm::Asid>,
    nr: usize,
    args: [usize; 6],
    began: u64,
    hold: u32,
    pages: [PageState; 2],
}

/// An NR 2 or NR 5 has entered and done nothing yet.
pub(crate) fn receive_begins(
    shared: &SharedKernel,
    cpu: CpuId,
    frame: &crate::kernel::trapframe::TrapFrame,
) -> Option<ReceiveCall> {
    let base = WATCHED.load(SeqCst);
    let args: [usize; 6] = core::array::from_fn(|i| frame.arg(i));
    let ptr = args[1];
    if base == 0 || !(base..base + 2 * PAGE_SIZE as u64).contains(&(ptr as u64)) {
        return None;
    }
    let tid = shared.current_tid_authoritative(cpu)?;
    let asid = shared.task_asid_option_split_read(tid);
    Some(ReceiveCall {
        tid,
        asid,
        nr: frame.syscall_num(),
        args,
        began: now(),
        hold: OPEN.load(SeqCst),
        pages: watched_pages(shared, asid),
    })
}

/// The immediate lane is done with it.
pub(crate) fn receive_ended(
    shared: &SharedKernel,
    cpu: CpuId,
    call: Option<ReceiveCall>,
    frame: &crate::kernel::trapframe::TrapFrame,
    outcome: &crate::kernel::syscall::RecvImmediateOutcome,
) {
    use crate::kernel::syscall::RecvImmediateOutcome as I;
    let Some(call) = call else {
        return;
    };
    let ended = now();
    let ([a, b], [c, d]) = (call.pages, watched_pages(shared, call.asid));
    let show = |p: PageState| (u8::from(p.0), u8::from(p.1), p.2);
    let (a, b, c, d) = (show(a), show(b), show(c), show(d));
    let result = match outcome {
        I::Answered(Ok(())) if frame.error_code().is_none() => "ok",
        I::Answered(_) => "refused",
        I::EmptyAwaitingPark => "empty",
        I::NoTakeAttempted(_) => "none",
    };
    // Two lines: one alone would not fit the log's.
    crate::yarm_log!(
        "VS2_RECV tid={} cpu={} asid={} nr={} ptr=0x{:x} len={} a3=0x{:x} a4=0x{:x} a5=0x{:x} hold={} result={} err={}",
        call.tid,
        cpu.0,
        call.asid.map_or(0, |asid| asid.0),
        call.nr,
        call.args[1],
        call.args[2],
        call.args[3],
        call.args[4],
        call.args[5],
        call.hold,
        result,
        frame.error_code().unwrap_or(0)
    );
    crate::yarm_log!(
        "VS2_RECV_PAGES tid={} begin_ns={} end_ns={} before={}/{}/{:x},{}/{}/{:x} after={}/{}/{:x},{}/{}/{:x}",
        call.tid,
        call.began,
        ended,
        a.0,
        a.1,
        a.2,
        b.0,
        b.1,
        b.2,
        c.0,
        c.1,
        c.2,
        d.0,
        d.1,
        d.2
    );
}

/// A clock call has asked for a private copy of `page`.
pub(crate) fn clock_copied(
    page: crate::kernel::boot::CowPage,
    outcome: crate::kernel::boot::CowRecovery,
) {
    copied("VS2_CLOCK_COPY", page, outcome);
}

/// A receive has asked for a private copy of `page`.
#[allow(dead_code)]
pub(crate) fn receive_copied(
    page: crate::kernel::boot::CowPage,
    outcome: crate::kernel::boot::CowRecovery,
) {
    let who = if page.parked.is_some() {
        "VS2_PARK_COPY"
    } else {
        "VS2_RECV_COPY"
    };
    copied(who, page, outcome);
}

type Shown = [(u8, u8, u64); 2];
fn sleeper_pages(shared: &SharedKernel, asid: crate::kernel::vm::Asid) -> Shown {
    pages_at(shared, Some(asid), SLEEPER_PAGES.load(SeqCst))
        .map(|p| (u8::from(p.0), u8::from(p.1), p.2))
}

/// A receiver's waiter record has been published, and its lock released.
pub(crate) fn waiter_published(
    endpoint: usize,
    generation: u64,
    record: crate::kernel::boot::EndpointWaiterRecord,
) {
    if SLEEPER.load(SeqCst) != record.receiver.tid.0 {
        return;
    }
    crate::yarm_log!(
        "VS2_PARKED tid={} asid={} wait_gen={} endpoint={}/{} at_ns={}",
        record.receiver.tid.0,
        record.receiver.asid.0,
        record.wait_generation,
        endpoint,
        generation,
        now()
    );
    SLEEPS[0].store(u64::from(record.receiver.asid.0), SeqCst);
    SLEEPS[2].store(endpoint as u64, SeqCst);
    SLEEPS[1].store(record.wait_generation, SeqCst);
}

/// Is the named thread asleep in the receive it published last, and no CPU's current thread? It
/// says so once a call finds it.
fn asleep(shared: &SharedKernel, cpu: CpuId, tag: u32) -> bool {
    let tid = SLEEPER.load(SeqCst);
    let [asid, wait, endpoint] = [0, 1, 2].map(|i| SLEEPS[i].load(SeqCst));
    if tid == 0 || wait == 0 {
        return false;
    }
    let asid = crate::kernel::vm::Asid(asid as u16);
    let blocked = matches!(
        shared.task_incarnation_status_split_read(tid, asid),
        Some(crate::kernel::task::TaskStatus::Blocked(
            crate::kernel::task::WaitReason::EndpointReceive(_)
        ))
    );
    let record = shared
        .with_ipc_split_mut(|ipc| ipc.endpoint_waiter_record(endpoint as usize))
        .is_some_and(|r| {
            r.receiver.tid.0 == tid && r.receiver.asid == asid && r.wait_generation == wait
        });
    let on = (0..crate::kernel::scheduler::MAX_CPUS)
        .find(|c| shared.current_tid_authoritative(CpuId(*c as u8)) == Some(tid));
    if !blocked || !record || on.is_some() {
        return false;
    }
    let [a, b] = sleeper_pages(shared, asid);
    crate::yarm_log!(
        "VS2_ASLEEP tag={} tid={} asid={} wait_gen={} seen_by_cpu={} at_ns={} pages={}/{}/{:x},{}/{}/{:x}",
        tag,
        tid,
        asid.0,
        wait,
        cpu.0,
        now(),
        a.0,
        a.1,
        a.2,
        b.0,
        b.1,
        b.2
    );
    true
}

/// A delivery into a sleeping receiver begins: the time, and the two pages. No lock is held.
pub(crate) fn delivery_begins(
    shared: &SharedKernel,
    out: &crate::kernel::boot::parked_delivery::ParkedOutput,
) -> Option<(u64, Shown)> {
    (SLEEPER.load(SeqCst) == out.to.receiver.tid.0)
        .then(|| (now(), sleeper_pages(shared, out.to.receiver.asid)))
}

/// It has stored its output. The receiver has not been woken yet, and no lock is held.
pub(crate) fn delivery_stored(
    shared: &SharedKernel,
    out: &crate::kernel::boot::parked_delivery::ParkedOutput,
    began: Option<(u64, Shown)>,
) {
    let Some((began, [a, b])) = began else {
        return;
    };
    let to = out.to;
    let [(payload, payload_len), (meta, meta_len)] = out.ranges;
    let ended = now();
    let [c, d] = sleeper_pages(shared, to.receiver.asid);
    // Two lines: one alone would not fit the log's.
    crate::yarm_log!(
        "VS2_PARK_STORED by={} cpu={} tid={} asid={} wait_gen={} endpoint={} payload=0x{:x}+{} meta=0x{:x}+{}",
        shared.current_tid_authoritative(out.cpu).unwrap_or(0),
        out.cpu.0,
        to.receiver.tid.0,
        to.receiver.asid.0,
        to.wait_generation,
        to.endpoint_idx,
        payload,
        payload_len,
        meta,
        meta_len
    );
    crate::yarm_log!(
        "VS2_PARK_PAGES tid={} wait_gen={} begin_ns={} end_ns={} before={}/{}/{:x},{}/{}/{:x} after={}/{}/{:x},{}/{}/{:x}",
        to.receiver.tid.0,
        to.wait_generation,
        began,
        ended,
        a.0,
        a.1,
        a.2,
        b.0,
        b.1,
        b.2,
        c.0,
        c.1,
        c.2,
        d.0,
        d.1,
        d.2
    );
}

fn copied(
    who: &str,
    page: crate::kernel::boot::CowPage,
    outcome: crate::kernel::boot::CowRecovery,
) {
    let (old, new) = match outcome {
        crate::kernel::boot::CowRecovery::Committed { old_phys, new_phys } => {
            (old_phys.0, new_phys.0)
        }
        _ => (0, 0),
    };
    crate::yarm_log!(
        "{} tid={} cpu={} asid={} va=0x{:x} outcome={} old_pa=0x{:x} new_pa=0x{:x}",
        who,
        page.tid,
        page.cpu.0,
        page.asid.0,
        page.page.0,
        outcome.reason(),
        old,
        new
    );
}

fn stores_to(page: crate::kernel::boot::CowPage) -> bool {
    let base = STORES.load(SeqCst);
    base != 0 && (base..base + 2 * PAGE_SIZE as u64).contains(&page.page.0)
}

/// The caller's two pages, as its address space has them.
fn page_report(shared: &SharedKernel, cpu: CpuId, tid: u64, tag: u32) {
    let asid = shared.task_asid_option_split_read(tid);
    let [a, b] = pages_at(shared, asid, STORES.load(SeqCst));
    crate::yarm_log!(
        "VS2_PAGES tag={} tid={} cpu={} asid={} hold={} pages={}/{}/{:x},{}/{}/{:x}",
        tag,
        tid,
        cpu.0,
        asid.map_or(0, |asid| asid.0),
        OPEN.load(SeqCst),
        u8::from(a.0),
        u8::from(a.1),
        a.2,
        u8::from(b.0),
        u8::from(b.1),
        b.2
    );
}

/// A private copy of `page` has completed its invalidation, and no byte is copied yet.
pub(crate) fn copy_fenced(page: crate::kernel::boot::CowPage, pending: bool) {
    if stores_to(page) {
        crate::yarm_log!(
            "VS2_FENCED tid={} cpu={} va=0x{:x} hold={} pending={}",
            page.tid,
            page.cpu.0,
            page.page.0,
            OPEN.load(SeqCst),
            u8::from(pending)
        );
    }
}

/// The page is copied and not installed. No lock is held: wait for another CPU's store if asked.
pub(crate) fn copy_in_hand(page: crate::kernel::boot::CowPage) {
    if !stores_to(page)
        || LINGER
            .compare_exchange(page.tid, 0, SeqCst, SeqCst)
            .is_err()
    {
        return;
    }
    STORED.store(NONE, SeqCst);
    let began = now();
    IN_HAND.store(1, SeqCst);
    while STORED.load(SeqCst) == NONE && now().saturating_sub(began) < LINGER_BOUND_NS {
        // The other CPU's store may fault and ask this CPU to drop its translation.
        #[cfg(target_arch = "x86_64")]
        let _ = crate::arch::x86_64::percpu::service_own_tlb_request(page.cpu);
        core::hint::spin_loop();
    }
    IN_HAND.store(NONE, SeqCst);
    crate::yarm_log!(
        "VS2_IN_HAND tid={} cpu={} va=0x{:x} hold={} begin_ns={} end_ns={} stored_cpu={}",
        page.tid,
        page.cpu.0,
        page.page.0,
        OPEN.load(SeqCst),
        began,
        now(),
        i64::from(STORED.load(SeqCst)) - 1
    );
}

/// The store-fault route has asked for a private copy of `page`.
pub(crate) fn fault_copied(
    page: crate::kernel::boot::CowPage,
    outcome: crate::kernel::boot::CowRecovery,
) {
    if stores_to(page) {
        crate::yarm_log!(
            "VS2_STORE_FAULT tid={} cpu={} asid={} va=0x{:x} hold={} outcome={}",
            page.tid,
            page.cpu.0,
            page.asid.0,
            page.page.0,
            OPEN.load(SeqCst),
            outcome.reason()
        );
    }
}

/// Is `fault` asked of this fork? Consumed when it is.
pub(crate) fn fails(parent: u64, fault: Fault) -> bool {
    let hit = parent == INIT_TID
        && FAULT
            .compare_exchange(fault as u32, NONE, SeqCst, SeqCst)
            .is_ok();
    if hit {
        crate::yarm_log!("VS2_FAULT_INJECTED parent={} step={:?}", parent, fault);
    }
    hit
}

/// The enqueue of a fork's child: place it, or refuse it.
pub(crate) fn child_enqueue(
    shared: &SharedKernel,
    cpu: CpuId,
    spawner: Option<u64>,
    child: u64,
) -> Result<(), KernelError> {
    let Some(slot) = FORKING.get(cpu.0 as usize) else {
        return Ok(());
    };
    let Some(parent) = spawner.filter(|tid| slot.load(SeqCst) == *tid) else {
        return Ok(());
    };
    slot.store(0, SeqCst);
    if fails(parent, Fault::Enqueue) {
        return Err(KernelError::SchedulerFull);
    }
    place(shared, parent, child);
    if parent == INIT_TID && BACKEND.swap(NONE, SeqCst) != NONE {
        give_backend_endpoint(shared, child);
    }
    Ok(())
}

/// Before the backend can run: RECEIVE on its endpoint, in some slot of its CNode.
fn give_backend_endpoint(shared: &SharedKernel, child: u64) {
    use crate::kernel::capabilities::{CapRights, Capability};
    let object = CapObject::Endpoint {
        index: BACKEND_EP[0].load(SeqCst) as usize,
        generation: BACKEND_EP[1].load(SeqCst),
    };
    let cap = shared.task_cnode_split(child).and_then(|cnode| {
        shared.with_capability_state_split_mut(|capability| {
            let space = capability
                .cnode_spaces
                .iter_mut()
                .flatten()
                .find(|space| space.id == cnode)?;
            crate::kernel::boot::kernel_mut(&mut space.cspace)
                .mint(Capability::new(object, CapRights::RECEIVE))
                .ok()
        })
    });
    BACKEND_CAP[1].store(cap.map_or(0, |cap| cap.0), SeqCst);
    BACKEND_CAP[0].store(child, SeqCst);
    crate::yarm_log!(
        "VS2_BACKEND_ENDPOINT child={} cap={}",
        child,
        cap.map_or(0, |cap| cap.0)
    );
}

/// NR 11: place init's next thread.
pub(crate) fn place(shared: &SharedKernel, parent: u64, tid: u64) {
    let want = HOME.load(SeqCst);
    if want == NONE || parent != INIT_TID {
        return;
    }
    let home = shared.fix_home_cpu_split(tid, CpuId(want as u8 - 1));
    crate::yarm_log!(
        "VS2_PLACE parent={} tid={} want={} home={}",
        parent,
        tid,
        want - 1,
        home.0
    );
}

struct Object {
    id: u64,
    phys: u64,
    pages: usize,
    excluded: bool,
    caps: u32,
    maps: u32,
    pins: u32,
}

fn objects(shared: &SharedKernel) -> (alloc::vec::Vec<Object>, usize) {
    shared.with_memory_split_mut(|memory| {
        let list = memory
            .memory_objects
            .iter()
            .flatten()
            .map(|object| Object {
                id: object.id,
                phys: object.phys.0,
                pages: object.len.div_ceil(PAGE_SIZE),
                excluded: object.fork_policy == ForkPolicy::Excluded,
                caps: object.cap_refcount,
                maps: object.map_refcount,
                pins: object.pin_refcount,
            })
            .collect();
        (list, memory.frame_allocator.free_frames())
    })
}

/// The object a capability is charged to.
fn charged(object: CapObject) -> Option<u64> {
    match object {
        CapObject::MemoryObject { id } | CapObject::DmaRegion { id, .. } => Some(id),
        _ => None,
    }
}

/// One distinct object of a detached space: the slot that names it first, how many do, and its
/// state before the settlement.
struct Debt {
    id: u64,
    slot: u64,
    owed: u32,
    was: Option<Object>,
}

pub(crate) struct Teardown {
    cnode: u64,
    traced: bool,
    slots: usize,
    debts: alloc::vec::Vec<Debt>,
}

/// A space has left the registry and nothing of it is given back yet. No lock is held.
pub(crate) fn teardown_begins(
    shared: &SharedKernel,
    cnode: u64,
    cspace: &crate::kernel::capabilities::CapabilitySpace,
) -> Option<Teardown> {
    if MARK.load(SeqCst) == u64::MAX {
        return None;
    }
    let mut trace = Teardown {
        cnode,
        traced: TRACED
            .compare_exchange(cnode, u64::MAX, SeqCst, SeqCst)
            .is_ok(),
        slots: 0,
        debts: alloc::vec::Vec::new(),
    };
    for cap in cspace.live_cap_ids() {
        trace.slots += 1;
        let Some(id) = cspace.get(cap).and_then(|held| charged(held.object)) else {
            continue;
        };
        match trace.debts.iter_mut().find(|debt| debt.id == id) {
            Some(debt) => debt.owed += 1,
            None => trace.debts.push(Debt {
                id,
                slot: cap.0 & 0xFFFF,
                owed: 1,
                was: None,
            }),
        }
    }
    for object in objects(shared).0 {
        if let Some(debt) = trace.debts.iter_mut().find(|debt| debt.id == object.id) {
            debt.was = Some(object);
        }
    }
    Some(trace)
}

/// The settlement is over. `wrong` counts the objects whose capability count did not fall by
/// exactly what the slots stood for.
pub(crate) fn teardown_ended(shared: &SharedKernel, trace: Option<Teardown>) {
    use core::fmt::Write;
    let Some(trace) = trace else {
        return;
    };
    let (now, _) = objects(shared);
    let after = |id: u64| now.iter().find(|object| object.id == id);
    let caps = |object: Option<&Object>| object.map_or(0, |object| object.caps);
    let (mut memory, mut returned, mut excluded, mut wrong) = (0u32, 0u32, 0usize, 0usize);
    for debt in &trace.debts {
        let fell = caps(debt.was.as_ref()).saturating_sub(caps(after(debt.id)));
        memory += debt.owed;
        returned += fell;
        excluded += usize::from(debt.was.as_ref().is_some_and(|object| object.excluded));
        wrong += usize::from(fell != debt.owed);
    }
    crate::yarm_log!(
        "VS2_TEARDOWN cnode={} slots={} memory={} distinct={} excluded={} returned={} wrong={} traced={}",
        trace.cnode,
        trace.slots,
        memory,
        trace.debts.len(),
        excluded,
        returned,
        wrong,
        u8::from(trace.traced)
    );
    if !trace.traced {
        return;
    }
    // id:slot:owed:excluded:pages:caps/maps/pins before:caps/maps/pins after, or `gone`.
    for (n, debts) in trace.debts.chunks(4).enumerate() {
        let mut rows = alloc::string::String::new();
        for debt in debts {
            let _ = write!(rows, "{}:{}:{}:", debt.id, debt.slot, debt.owed);
            let _ = match &debt.was {
                Some(o) => write!(
                    rows,
                    "{}:{}:{}/{}/{}:",
                    u8::from(o.excluded),
                    o.pages,
                    o.caps,
                    o.maps,
                    o.pins
                ),
                None => write!(rows, "missing:"),
            };
            let _ = match after(debt.id) {
                Some(o) => write!(rows, "{}/{}/{},", o.caps, o.maps, o.pins),
                None => write!(rows, "gone,"),
            };
        }
        crate::yarm_log!(
            "VS2_DEBTS cnode={} from={} rows={}",
            trace.cnode,
            n * 4,
            rows
        );
    }
}

/// Every live object's capability count against the slots, over all spaces, that name it: the two
/// totals, and the objects for which they differ.
fn reconcile(shared: &SharedKernel, list: &[Object]) -> (u32, u32, usize) {
    let mut named: alloc::vec::Vec<u32> = list.iter().map(|_| 0).collect();
    shared.with_capability_state_split_mut(|capability| {
        for space in capability.cnode_spaces.iter().flatten() {
            let cspace = crate::kernel::boot::kernel_ref(&space.cspace);
            for cap in cspace.live_cap_ids() {
                let id = cspace.get(cap).and_then(|held| charged(held.object));
                if let Some(at) = id.and_then(|id| list.iter().position(|o| o.id == id)) {
                    named[at] += 1;
                }
            }
        }
    });
    (
        named.iter().sum(),
        list.iter().map(|o| o.caps).sum(),
        list.iter()
            .zip(&named)
            .filter(|(o, named)| o.caps != **named)
            .count(),
    )
}

/// Checkpoint `tag`. The domains are read one after the other, so the cell takes it when nothing
/// else runs. Lists the excluded objects, and at checkpoint 10, the last, every object made since
/// checkpoint 0.
fn ledger(shared: &SharedKernel, cpu: CpuId, tid: u64, tag: u32) {
    let (list, free) = objects(shared);
    let (envelopes, transfers) = shared.with_ipc_split_mut(|ipc| {
        (
            ipc.transfer_envelopes.iter().flatten().count(),
            ipc.active_transfer_mappings.iter().flatten().count(),
        )
    });
    let tasks = shared.with_task_tcbs_split_mut(|tcbs| {
        tcbs.iter()
            .flatten()
            .filter(|tcb| tcb.status != crate::kernel::task::TaskStatus::Dead)
            .count()
    });
    let slots = shared.cnode_capacity_breakdown_split();
    let excluded = list.iter().filter(|object| object.excluded).count();
    if tag == 0 {
        MARK.store(
            list.iter().map(|object| object.id).max().unwrap_or(0),
            SeqCst,
        );
    }
    let (named, counted, unmatched) = reconcile(shared, &list);
    crate::yarm_log!(
        "VS2_LEDGER tag={} tid={} cpu={} ns={} objects={} excluded={} envelopes={} transfers={} tasks={} cnodes={} slots={} free_frames={} memory_slots={} memory_refs={} unmatched={}",
        tag,
        tid,
        cpu.0,
        now(),
        list.len(),
        excluded,
        envelopes,
        transfers,
        tasks,
        slots.len(),
        slots.iter().map(|(_, _, used)| used).sum::<usize>(),
        free,
        named,
        counted,
        unmatched
    );
    for object in list
        .iter()
        .filter(|o| o.excluded || (tag == 10 && o.id > MARK.load(SeqCst)))
    {
        crate::yarm_log!(
            "VS2_OBJECT tag={} id={} excluded={} phys=0x{:x} pages={} caps={} maps={} pins={}",
            tag,
            object.id,
            u8::from(object.excluded),
            object.phys,
            object.pages,
            object.caps,
            object.maps,
            object.pins
        );
    }
}

/// What process `tid` can reach of excluded memory, by identity: the pages of its address space
/// that translate to a live excluded object's frames, and the slots of its CNode that name one.
fn view(shared: &SharedKernel, tag: u32, tid: u64) {
    let (list, _) = objects(shared);
    let owner = |pa: u64| {
        list.iter()
            .find(|o| o.excluded && o.phys <= pa && pa < o.phys + (o.pages * PAGE_SIZE) as u64)
    };
    let Some(asid) = shared.task_asid_option_split_read(tid) else {
        crate::yarm_log!("VS2_VIEW tag={} tid={} present=0", tag, tid);
        return;
    };
    let (mut runs, mut mapped, mut marked, mut writable) = (0usize, 0usize, 0usize, 0usize);
    let mut first = 0u64;
    shared.with_vm_user_spaces_split_mut(|spaces| {
        let Some(space) = spaces.get(asid) else {
            return;
        };
        while let Some((virt, mapping, pages)) = space.run_at(runs) {
            if space.run_policy_at(runs) == Some(ForkPolicy::Excluded) {
                marked += pages;
            }
            for page in 0..pages as u64 {
                if owner(mapping.phys.0 + page * PAGE_SIZE as u64).is_some() {
                    if mapped == 0 {
                        first = virt.0 + page * PAGE_SIZE as u64;
                    }
                    mapped += 1;
                    writable += usize::from(mapping.flags.write);
                }
            }
            runs += 1;
        }
    });
    let (mut slots, mut memory_caps, mut excluded_caps, mut object, mut slot) =
        (0usize, 0usize, 0usize, 0u64, 0u64);
    if let Some(cnode) = shared.task_cnode_split(tid) {
        shared.with_capability_state_split_mut(|capability| {
            let Some(space) = capability
                .cnode_spaces
                .iter()
                .flatten()
                .find(|space| space.id == cnode)
            else {
                return;
            };
            let cspace = crate::kernel::boot::kernel_ref(&space.cspace);
            for cap in cspace.live_cap_ids() {
                slots += 1;
                let Some(CapObject::MemoryObject { id } | CapObject::DmaRegion { id, .. }) =
                    cspace.get(cap).map(|c| c.object)
                else {
                    continue;
                };
                memory_caps += 1;
                if list.iter().any(|o| o.excluded && o.id == id) {
                    excluded_caps += 1;
                    (object, slot) = (id, cap.0);
                }
            }
        });
    }
    crate::yarm_log!(
        "VS2_VIEW tag={} tid={} present=1 asid={} runs={} excluded_pages={} marked_pages={} writable_pages={} first=0x{:x} slots={} memory_caps={} excluded_caps={} object={} cap={}",
        tag,
        tid,
        asid.0,
        runs,
        mapped,
        marked,
        writable,
        first,
        slots,
        memory_caps,
        excluded_caps,
        object,
        slot
    );
}

/// The endpoints init's cell uses, packed into its startup slots 5, 13 and 14: SEND on the
/// backend's endpoint, and three endpoints with both rights.
pub(crate) fn provision(
    kernel: &mut crate::kernel::boot::KernelState,
    init_args: &mut [u64],
    init_tid: u64,
) {
    use crate::kernel::capabilities::{CapRights, Capability};
    if init_args[5] != 0 || init_args[13] != 0 || init_args[14] != 0 {
        crate::yarm_log!("VS2_PROVISION_FAIL step=slots_taken");
        return;
    }
    let Some(cnode) = kernel.task_cnode(init_tid) else {
        crate::yarm_log!("VS2_PROVISION_FAIL step=cnode");
        return;
    };
    let mut caps = [0u64; 4];
    for (n, slot) in caps.iter_mut().enumerate() {
        let object = kernel
            .create_endpoint(8)
            .ok()
            .and_then(|(_, _, recv)| kernel.current_task_capability(recv))
            .map(|c| c.object);
        let Some(object @ CapObject::Endpoint { index, generation }) = object else {
            crate::yarm_log!("VS2_PROVISION_FAIL step=endpoint n={}", n);
            return;
        };
        let rights = if n == 0 {
            BACKEND_EP[0].store(index as u64, SeqCst);
            BACKEND_EP[1].store(generation, SeqCst);
            CapRights::SEND
        } else {
            CapRights::SEND | CapRights::RECEIVE
        };
        match kernel.mint_capability_in_cnode(cnode, Capability::new(object, rights)) {
            Ok(cap) => *slot = cap.0,
            Err(e) => {
                crate::yarm_log!("VS2_PROVISION_FAIL step=mint n={} err={:?}", n, e);
                return;
            }
        }
    }
    init_args[5] = SELECTOR | caps[3] << 32;
    init_args[13] = caps[0];
    init_args[14] = caps[1] | caps[2] << 32;
    crate::yarm_log!(
        "VS2_PROVISION_OK init_tid={} b_send={} own={} up={} down={}",
        init_tid,
        caps[0],
        caps[1],
        caps[2],
        caps[3]
    );
}
