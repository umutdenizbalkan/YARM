#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""RISCV-STRICT1 — what the RISC-V core smoke owes the image it actually booted.

The RISC-V core smoke (scripts/qemu-riscv64-core-smoke.sh) grades every boot with one spawn census,
one required-marker list and one split-dispatch census. Those were written for the ORDINARY core
image. These witness images do more, or less, by design:

  vfs-fd-witness     init (init/vfs_fd_witness.rs) spawns a SECOND ramfs (one more NR 29), forks
                     once (NR 12) and runs a second thread; the thread and the fork child exit
                     (NR 16 each). Its ordinary calls to VFS may take the NR 6 deliver route when
                     VFS's dispatcher is blocked on the other CPU (`finalized=1`, zero or more).
                     Nothing else changes.
  vfs-mount-witness  init (init/vfs_mount_witness.rs) registers /ram ITSELF, through the authorized
                     stage + commit, instead of the ordinary registration, so the ordinary
                     `VFS_MOUNT_REGISTER_RAMFS_OK` is never printed. Nothing else changes.
  vfs-lifetime-witness
                     init (init/vfs_lifetime_witness.rs, VFS-LIFETIME1) launches ramfs_srv four more
                     times through PM (four more NR 29, `result=ok`), drives five failed grant
                     handoffs through PM's witness image 14, of which exactly ONE reaches NR 29 and is
                     refused there (`result=handled_err code=2`, InvalidArgs: the fixture is not an
                     ELF), and forks once (NR 12); the fork child exits (NR 16). Nothing else changes.
  storage-transport-witness
                     init (init/storage_transport_witness.rs, STORAGE-TRANSPORT1) launches one
                     replacement block service (image 9) and one replacement blkcache (image 8)
                     through PM (two more NR 29, `result=ok`), and forks once (NR 12) for the owner
                     that exits with a request outstanding; the fork child exits (NR 16) and PM
                     reaps it (one NR 31, `result=ok`). In its queue step blkcache's call parks on
                     the block service's full endpoint (one NR 6 `result=post_work_committed`: NR 6
                     has no send timeout, finding F18). Nothing else changes.
  vfs-perf-witness   init (init/vfs_perf_witness.rs, VFS-PERF1) launches ramfs_srv four more times
                     through PM (four more NR 29, `result=ok`): the healthy mount B and three
                     benchmark clients. Its clients' calls may reach VFS blocked on another CPU and
                     take the NR 6 deliver route (`finalized=1`, each with its
                     IPCCALL_DELIVER_SPLIT_OK). No fork. VFS-SESSION1's witnesses add, each named
                     by init: the exit round's two clients (VS1_ABANDON round=exit x_tid y_tid) and
                     the direct witness's exit-test client (VS1_D_EXIT x_tid), each one more
                     image-11 NR 29 and one NR 16 (the client exits); and, per full-queue
                     repetition (VS1_FULL_D part=1), one parked call by a VFS thread on the stalled
                     mount's full endpoint (IPCCALL_PARK_SPLIT_PUBLISHED, its NR 6 dispatch
                     `result=post_work_committed finalized=0`: NR 6 has no send timeout, F18).
                     Nothing else changes.
  vm-shared2-witness init (init/vm_shared2_witness.rs, VM-SHARED2) forks its backend, one child per
                     case and one client that forks a child of its own (NR 12 each), and forks six
                     times to be refused; every child exits (NR 16) except the one of L9, which ends
                     on its one unhandled page fault; PM reaps every one of them (NR 31), at times
                     asked once too early. Init's calls to PM may take the NR 6 deliver route.
                     Nothing else changes.
  vm-copyout3-witness the same init with deliveries into a sleeping receiver in place of the cases (VM-COPYOUT3):
                     init's children, one by the sibling thread, each exited and reaped; no refused fork, no
                     fault. Init's calls may be delivered to PM and, being the subject, to the sibling.

The workload is never chosen by a caller. It is derived from the boot's verified ARTIFACT_BINDING
line (scripts/artifact-provenance.py `verify`): the features the bound kernel and initramfs were
built with. Any other image, the terminal-fault cell included, is graded exactly as before.

RISCV-CENSUS2 layers (doc/KERNEL_UNLOCKING.md, RISCV-CENSUS2):
  1. evidence: scripts/riscv64_census.py `Evidence`, one bounded pass over the log;
  2. generic lifecycle verifiers, in the same library: spawns, forks, exits, deliveries along
     declared routes, parks, reaps and VFS lane proofs;
  3. the workload declarations below. Each one names its tasks from the boot's own markers,
     declares their routes and the dispatch classes it owns (`owned`), and calls (2).
  The smoke makes ONE call, `census`, for every image. It counts each class the declaration owns
  independently with `rg -c` and keeps the generic retired-set sum. To add a workload, add a
  declaration returning (fails, facts, owned), its feature to WORKLOADS, and its branch in
  `census`. The shell does not change.

Subcommands (each prints `[fail] …` lines and exits 1 on any failure, 0 otherwise):
  profile  --binding LINE   print `RISCV_WORKLOAD profile=<core|vfs-fd-witness|vfs-mount-witness|...>`
                            (refuses a failed binding, or a kernel and initramfs that disagree, or
                            both witness workloads in one image).
  census LOG --workload W --binding LINE
                            the census's one call (RISCV-CENSUS2). W must be the workload the
                            binding derives; a binding that derives another one, or none, fails.
                            It grades W's obligations below. Its last line is
                            `RISCV_WORKLOAD_CENSUS workload=W nr29_extra=N nr29_refusals=R nrs=…`,
                            the NR 29 dispatches W adds to the core chain's five and the dispatch
                            classes beyond the generic retired set that the shell may count for W.
                            Exits 2 for a workload with no declaration.
  fd LOG                    the fd witness's extra obligations, each tied to its own task:
      SPAWN  exactly six SPAWN_FROM_MO_OK, two of them image 11: one is the ordinary ramfs
             (INIT_RAMFS_SPAWN_OK child_tid, VC1C_BEGIN tid_a), the other is the witness's second
             ramfs (VC1C_SECOND_RAMFS tid_b mount_status=0), and VC1C_FD_WITNESS_SEAL names both.
  life LOG                  the lifetime witness's extra obligations, each tied to its own task:
      SPAWN  exactly nine SPAWN_FROM_MO_OK (the core five and the witness's four image-11 launches,
             each a VL1_CYCLE spawned=1 naming that tid); exactly nine NR 29 `result=ok` and ONE
             `result=handled_err code=2`, which follows the only VL1_GRANT_USE image_id=14 and
             precedes the next of PM's five VL1_PM_SPAWN_REFUSED_EXPECTED (one per failed
             handoff); init's VL1_WITNESS_DONE driver_ok=1.
      FORK / EXIT  as the fd witness's, for the one fork child (VL1_FORK_PARENT_WAKE child=C,
             which logged VL1_CHILD_EXIT): one NR 12 `result=ok` finalized once, one
             FORK_TXN_COMMITTED of C by init, one NR 16 for C with its exit records.
      FORK   exactly one NR 12 dispatch, `result=ok`, finalized once; exactly one
             FORK_TXN_COMMITTED, by init (VC1C_BEGIN's tid) of the witness's fork child
             (VC1C_FORK_PARENT child=C, which logged VC1C_CHILD_EXIT).
      EXIT   exactly two NR 16 dispatches, each `result=queue_advance_committed outgoing=T
             captured=0 committed=0` (an exiting task is never captured: U9-EXIT1 §3), one for the
             witness's second thread (VC1C_THREAD tid=T, which logged VC1C_THREAD_EXIT) and one for
             its fork child; for each T exactly one EXIT_TASK_SYSCALL_DISPATCHED nr=16 tid=T
             result=ok, one EXIT_TASK_LIFECYCLE_TRANSITION tid=T syscall_returns=0 result=ok, one
             EXIT_TASK_CLAIM_RETIRED tid=T code=0, and one QUEUE_ADVANCING_DISPATCH_DEFERRED
             reason=exit_current_task_switch_required tid=T on the dispatch's own CPU.
      DELIVER  zero or more NR 6 dispatches, each `result=post_work_committed finalized=1` and
             paired in order with one IPCCALL_DELIVER_SPLIT_OK result=ok whose caller is init, the
             thread or the fork child, whose receiver is VFS's dispatcher (VFS_SRV_ENTRY) and whose
             endpoint is one that dispatcher receives on (D2_RECV_WAITER_PUBLISH); each record
             incarnation executed once (REPLY_CAP_RANK_SEAM_BEGIN) and every reply-cap execution
             finished `result=ok`. No two deliveries share a record.
  mount LOG                 the mount witness's positive registration evidence, graded by the
                            UNMODIFIED mount grader (scripts/grade-vfs-mount-witness.py, loaded as
                            a module): its CORE rule (with the core smoke's own rc taken as 0 —
                            the smoke is what is running), IDENTITY (exactly one /ram publication,
                            the VFS-local capability VFS received, never the sender's number, every
                            /ram/ forward on it) and BYTES (the exact 192 bytes).
  st1 LOG                   the storage transport witness's extra obligations: exactly seven
                            SPAWN_FROM_MO_OK and seven NR 29 `result=ok` (the core five, the
                            replacement block service ST1_BACKEND_REPLACE new_tid and the replacement
                            blkcache ST1_CACHE_REPLACE new_tid, image 9 and image 8 respectively);
                            FORK / EXIT as the lifetime witness's, for the owner child named by init's
                            ST1_OWNER_EXIT child=C, which logged ST1_CHILD_EXIT; init's
                            ST1_WITNESS_DONE ok=1; NR 6 dispatches only on two post-work routes:
                            one `finalized=1` per IPCCALL_DELIVER_SPLIT_OK (a call delivered to a
                            receiver blocked on another CPU), and exactly one parked call
                            (`post_work_committed finalized=0`) of blkcache (init's
                            INIT_BLKCACHE_SPAWN_V5_CALL_RETURN child_tid) inside the queue step
                            (its one IPCCALL_PARK_SPLIT_PUBLISHED between ST1_QUEUE_BEGIN and
                            ST1_QUEUE); exactly one NR 31 dispatch, `result=ok`, finalized once,
                            and PM's one PM_ST1_REAP_EXITED_CHILD tid=C sender_tid=1 status=0.
                            RISCV-CENSUS2: blkcache's park is on an endpoint only a block service
                            (the core chain's or the replacement) receives on; each delivery is a
                            client (init, the owner child) -> blkcache or blkcache -> block service
                            call on the receiver's own endpoint, its reply record executed once.
  perf LOG --binding LINE   the VFS benchmark's extra obligations: exactly nine SPAWN_FROM_MO_OK and
                            nine NR 29 `result=ok` (the core five, mount B named by init's VP1_MOUNT_B
                            tid status=0 and the three clients named by its VP1_CLIENT tid, each one
                            image-11 spawn), plus one per exited client init names (VS1_ABANDON
                            round=exit, VS1_D_EXIT); init's VP1_SEAL result=ok; NR 6 dispatches on
                            the deliver route, one `finalized=1` per IPCCALL_DELIVER_SPLIT_OK, and
                            exactly one parked call (`finalized=0`) by a VFS thread per full-queue
                            repetition; no NR 12; exactly one NR 16 per exited client, by it.
                            RISCV-CENSUS2: each delivery is on a declared route (client->VFS on an
                            endpoint VFS's dispatcher receives on; the dispatcher or one of its
                            proven lanes -> ramfs A or mount B on that backend's own endpoint;
                            init or a VS1_D_EXIT client -> mount B), with its own reply record
                            executed once; each park is by a proven lane or the dispatcher, on
                            ramfs A's or mount B's own endpoint; each exit has the task's own
                            kernel exit records; a VR1 fork is finalized once.
                            SETTLE_EXIT (VFS-RING1 recovery): where the binding verifies both
                            images as `nr6-settle-witness` (the claimed-receiver witness), exactly
                            ONE more NR 16, by the thread T init names in its unique
                            VR1_SETTLE_PAIR_SECOND thread=T spawned=1 (never one of init's other
                            tasks), with T's own exit records (as EXIT below) and code 0. Any other
                            image owes no such exit, so the same extra NR 16 fails FORK/EXIT there.
                            SEAL (VFS-RING1 recovery): exactly one VP1_SEAL, init's, well formed
                            (`result=ok|fail fails=N b_tid=B a_tid=A`, B mount B), whose result and
                            failure count agree (ok exactly when fails=0); it must be result=ok on
                            every image but the refusal control.
                            REFUSE (VFS-RING1 recovery): where the binding verifies both images as
                            exactly the refusal control (`vfs-perf-witness`, `nr6-settle-witness`
                            and `nc-nr6-waiter-refuse`, nothing else), its injected refusal must be
                            in the boot: every IPCCALL_QUEUED_SPLIT_REFUSED reason=waiter_ordering
                            paired, per task and in order, with the IPCCALL_QUEUED_SPLIT_ORDERING
                            reason=waiter_appeared result=would_block it follows (same task and
                            endpoint), each by one of the benchmark's own tasks, and at least one of
                            them the settle thread T's own call to an endpoint VFS's dispatcher
                            receives on, refused at found=receiver_not_claimable: the disputed
                            interleaving itself. A seal of result=fail is then the refusal's own
                            consequence. Any other image refuses no call that way.
  vs2 LOG                   the fork-exclusion witness's extra obligations (VM-SHARED2): no NR 29
                            beyond the core five; NR 12 `result=ok` once per child init names
                            (VS2_SETUP b, VS2_FORK child, VS2_L6_FORK child, VS2_TEARDOWN_ROUND v,
                            VS2_L8_PARENT q, g by q, and the sibling's VS2_ORDER_FORK child), plus one per fork it says was refused (VS2_FORK child=-1,
                            VS2_FORK_RAW), each with its unwind record; one NR 16 with its exit
                            records per child except L9's, whose one PAGE_FAULT_UNHANDLED is the only
                            one of the boot; NR 31 `result=ok` once per child, PM's
                            PM_ST1_REAP_EXITED_CHILD status=0 for each, and one `handled_err` per
                            early one (status=6); NR 6 only as init's calls delivered to PM; init's
                            VS2_DONE ok=1.
  vc3 LOG                   the same for the parked-delivery image (VM-COPYOUT3): children are VS2_SETUP b,
                            VS2_FORK child and the sibling's VS2_PARK_FORK child; no fork refused, no fault;
                            NR 6 as init's calls delivered to PM or to the sibling.
  --self-test               the rules on synthetic boots.
"""
import importlib.util
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))


def _lib():
    spec = importlib.util.spec_from_file_location("riscv64_census", os.path.join(HERE, "riscv64_census.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


C = _lib()
Evidence, Route, kv, one = C.Evidence, C.Route, C.kv, C.one
DISPATCH = C.DISPATCH

FD, MOUNT, LIFE = "vfs-fd-witness", "vfs-mount-witness", "vfs-lifetime-witness"
ST1 = "storage-transport-witness"
PERF = "vfs-perf-witness"
SETTLE = "nr6-settle-witness"  # VFS-RING1 recovery: the claimed-receiver witness (a perf image)
REFUSE = "nc-nr6-waiter-refuse"  # VFS-RING1 recovery: its refusal control (the pre-repair policy)
REFUSE_IMAGE = frozenset((PERF, SETTLE, REFUSE))
VS2 = "vm-shared2-witness"
VC3 = "vm-copyout3-witness"
WORKLOADS = (FD, MOUNT, LIFE, ST1, PERF, VS2, VC3)
PERF_SPAWNS = 4                # VFS-PERF1: mount B and three clients, all image 11
CORE_IMAGE_SPAWNS = len(C.CORE_IMAGES)  # the ordinary census: images 7, 8, 9, 11, 12
MOUNT_RULES = ("CORE", "IDENTITY", "BYTES")

# RISCV-CENSUS2: the USER_LOG tags and raw substrings the declarations below read (the evidence pass
# keeps nothing else).
TAGS = frozenset((
    "VC1C_BEGIN", "VC1C_SECOND_RAMFS", "VC1C_FD_WITNESS_SEAL", "VC1C_THREAD", "VC1C_THREAD_EXIT",
    "VC1C_FORK_PARENT", "VC1C_CHILD_EXIT", "INIT_RAMFS_SPAWN_OK", "VFS_SRV_ENTRY", "VFS_LANE_START",
    "VFS_MOUNT_LANE", "VL1_BEGIN", "VL1_WITNESS_DONE", "VL1_FORK_PARENT_WAKE", "VL1_CHILD_EXIT", "VL1_CYCLE",
    "ST1_BEGIN", "ST1_WITNESS_DONE", "ST1_OWNER_EXIT", "ST1_CHILD_EXIT", "ST1_BACKEND_REPLACE",
    "ST1_CACHE_REPLACE", "INIT_BLKCACHE_SPAWN_V5_CALL_RETURN", "PM_ST1_REAP_EXITED_CHILD", "VP1_BEGIN",
    "VP1_SEAL", "VP1_MOUNT_B", "VP1_CLIENT", "VS1_ABANDON", "VS1_D_EXIT", "VR1_EXIT", "VR1_FORK_PARENT",
    "VS1_FULL_D", "VR1_SETTLE_PAIR_SECOND", "VS2_BEGIN", "VS2_DONE", "VS2_SETUP", "VS2_FORK", "VS2_FORK_RAW",
    "VS2_L6_FORK", "VS2_ORDER_FORK", "VS2_L8_PARENT", "VS2_L9", "VS2_TEARDOWN_ROUND",
    "VS2_PARK_FORK"))
SUBSTRINGS = ("VL1_GRANT_USE ", "msg=VL1_PM_SPAWN_REFUSED_EXPECTED ", "msg=ST1_QUEUE_BEGIN ", "msg=ST1_QUEUE ",
              "FORK_TXN_UNWOUND", "PAGE_FAULT_UNHANDLED ")


def evidence(src):
    """An Evidence from a log path, or from a list of complete lines (the self-test's boots)."""
    if isinstance(src, Evidence):
        return src
    if isinstance(src, str):
        return Evidence.from_path(src, tags=TAGS, substrings=SUBSTRINGS)
    return Evidence.from_lines(src, tags=TAGS, substrings=SUBSTRINGS)


def feats(v):
    return set() if v in (None, "", "none") else set(v.split(","))


def profile(binding):
    """(profile, failures) from one ARTIFACT_BINDING line."""
    if not binding or not binding.startswith("ARTIFACT_BINDING "):
        return None, ["no ARTIFACT_BINDING line to derive the workload from"]
    f = kv(binding)
    if f.get("arch") != "riscv64" or f.get("result") != "ok":
        return None, [f"the binding is not a verified riscv64 boot set ({f.get('arch')}, {f.get('result')})"]
    k, i = feats(f.get("kernel_features")), feats(f.get("initramfs_features"))
    for w in WORKLOADS:
        if (w in k) != (w in i):
            return None, [f"the bound kernel and initramfs disagree on {w} "
                          f"(kernel={f.get('kernel_features')} initramfs={f.get('initramfs_features')})"]
    carried = [w for w in WORKLOADS if w in i]
    if len(carried) > 1:
        return None, [f"one image carries {' and '.join(carried)}; no one workload's obligations apply"]
    return (carried[0] if carried else "core"), []


def load(path):
    """The mount grader's input: the complete, non-empty lines (a cut final record dropped)."""
    with open(path, "r", errors="replace") as fh:
        text = fh.read()
    lines = text.replace("\r", "\n").split("\n")
    if text and not text.endswith(("\n", "\r")):
        lines = lines[:-1]
    return [x for x in lines if x]


# ---------------------------------------------------------------------------------------------
# Shared topology: VFS's dispatcher, its proven lanes and the routes a VFS workload's calls take.

def vfs_topology(ev, fails, needed):
    """(dispatcher tid, {lane tid: creation index}). The dispatcher is the one VFS_SRV_ENTRY task;
    when `needed` (the boot has NR 6 route records) and it is not unique, DELIVER fails."""
    vfs = [t for t, _ in ev.users("VFS_SRV_ENTRY")]
    if len(vfs) != 1:
        if needed:
            fails.append(f"DELIVER: {len(vfs)} VFS_SRV_ENTRY records, so VFS's dispatcher is not known")
        return None, {}
    return vfs[0], C.vfs_lanes(ev, vfs[0])


def vfs_routes(vfs_tid, lanes, clients, backends):
    """The two routes of a VFS workload.
    * client→VFS: a workload client's call to VFS's dispatcher, on an endpoint the dispatcher
      receives on.
    * VFS→backend: VFS forwarding a request to a mounted RAMFS backend, on that backend's own
      endpoint. The caller is the dispatcher (`service.rs` `call_backend`) or one of its proven lanes
      (`lanes.rs`), and a lane's creation precedes its call."""
    if vfs_tid is None:
        return []
    return [Route("client->VFS", clients, {vfs_tid}),
            Route("VFS->backend", set(lanes) | {vfs_tid}, backends, own=True, created=lanes)]


# ---------------------------------------------------------------------------------------------
# Workload declarations. Each one names its tasks from its own evidence (init's markers, never a
# constant TID), declares what they owe, and lets the generic verifiers check it. The result is
# (fails, facts, owned), where `owned` is what the shell's retired-set sum may count for this image:
# {nr: …} classes and the NR 29 extras.

FD_OWNED = {"nrs": (6, 12, 16), "nr29_extra": 1, "nr29_refusals": 0}


def fd(src):
    ev = evidence(src)
    fails, facts = [], {}
    begin = one(ev.users("VC1C_BEGIN"), "VC1C_BEGIN", fails)
    second = one(ev.users("VC1C_SECOND_RAMFS"), "VC1C_SECOND_RAMFS", fails)
    seal = one(ev.users("VC1C_FD_WITNESS_SEAL"), "VC1C_FD_WITNESS_SEAL", fails)
    thread = one(ev.users("VC1C_THREAD"), "VC1C_THREAD", fails)
    tex = one(ev.users("VC1C_THREAD_EXIT"), "VC1C_THREAD_EXIT", fails)
    parent = one(ev.users("VC1C_FORK_PARENT"), "VC1C_FORK_PARENT", fails)
    cex = one(ev.users("VC1C_CHILD_EXIT"), "VC1C_CHILD_EXIT", fails)
    if None in (begin, second, seal, thread, tex, parent, cex):
        return [f"WITNESS: {x}" for x in fails], facts, FD_OWNED
    init = begin[0]
    tid_a, tid_b = begin[1].get("tid_a"), second[1].get("tid_b")
    t, c = thread[1].get("tid"), parent[1].get("child")
    facts.update(init=init, ramfs_a=tid_a, ramfs_b=tid_b, thread=t, fork_child=c)
    for who, rec in (("VC1C_SECOND_RAMFS", second), ("VC1C_THREAD", thread),
                     ("VC1C_FORK_PARENT", parent), ("VC1C_FD_WITNESS_SEAL", seal)):
        if rec[0] != init:
            fails.append(f"WITNESS: {who} logged by tid {rec[0]}, not init {init}")
    if second[1].get("mount_status") != "0":
        fails.append(f"WITNESS: the second ramfs mount status is {second[1].get('mount_status')}")
    if (seal[1].get("result"), seal[1].get("tid_a"), seal[1].get("tid_b")) != ("ok", tid_a, tid_b):
        fails.append(f"WITNESS: the seal {seal[1]} does not name ramfs {tid_a} and {tid_b} with result=ok")
    if tex[0] != t:
        fails.append(f"WITNESS: VC1C_THREAD_EXIT logged by tid {tex[0]}, not the thread {t}")
    if cex[0] != c:
        fails.append(f"WITNESS: VC1C_CHILD_EXIT logged by tid {cex[0]}, not the fork child {c}")
    if len({init, tid_a, tid_b, t, c}) != 5:
        fails.append(f"WITNESS: the witness tasks are not distinct ({init}, {tid_a}, {tid_b}, {t}, {c})")
    # SPAWN: the core chain (its image 11 is the ordinary ramfs A) and the second ramfs B.
    n29 = C.spawns(ev, [(tid_b, "11", "the second ramfs")], fails, dispatches=False)
    ram = sorted(o.get("spawned_tid") for o in ev.records("SPAWN_FROM_MO_OK ") if o.get("image_id") == "11")
    if ram != sorted([tid_a, tid_b]):
        fails.append(f"SPAWN: image-11 spawns {ram} are not the ordinary ramfs {tid_a} and the second ramfs {tid_b}")
    init_ram = [f.get("child_tid") for _, f in ev.users("INIT_RAMFS_SPAWN_OK")]
    if init_ram != [tid_a]:
        fails.append(f"SPAWN: INIT_RAMFS_SPAWN_OK {init_ram} is not the ordinary ramfs {tid_a}")
    n12 = C.forks(ev, [(init, c)], fails)
    n16 = C.exits(ev, [t, c], fails)
    # DELIVER: zero or more NR 6 deliveries (timing decides), each along a declared route; no park.
    vfs_tid, lanes = vfs_topology(ev, fails, bool(ev.d("6") or ev.records("IPCCALL_DELIVER_SPLIT_OK ")))
    routes = vfs_routes(vfs_tid, lanes, {init, t, c}, {tid_a, tid_b})
    C.nr6_dispositions(ev, fails, parks_allowed=False)
    n6 = C.deliveries(ev, routes, fails)
    C.parks(ev, set(), set(), fails, rule="DELIVER")
    facts.update(nr12=n12, nr16=n16, nr29_ok=n29, nr6=n6)
    return fails, facts, FD_OWNED


LIFE_LAUNCHES = 4          # success_1..3 and after: image 11 each
LIFE_FAILED = 5            # the failed handoffs: PM refuses image 14 once each
NR29_REFUSED = "2"         # InvalidArgs: the fixture is not an ELF


def life(src):
    ev = evidence(src)
    fails, facts = [], {}
    begin = one(ev.users("VL1_BEGIN"), "VL1_BEGIN", fails)
    done = one(ev.users("VL1_WITNESS_DONE"), "VL1_WITNESS_DONE", fails)
    wake = one(ev.users("VL1_FORK_PARENT_WAKE"), "VL1_FORK_PARENT_WAKE", fails)
    cex = one(ev.users("VL1_CHILD_EXIT"), "VL1_CHILD_EXIT", fails)
    owned = {"nrs": (12, 16), "nr29_extra": LIFE_LAUNCHES + 1, "nr29_refusals": 1}
    if None in (begin, done, wake, cex):
        return [f"WITNESS: {x}" for x in fails], facts, owned
    init, c = begin[0], wake[1].get("child")
    facts.update(init=init, fork_child=c)
    if done[0] != init or done[1].get("driver_ok") != "1":
        fails.append(f"WITNESS: VL1_WITNESS_DONE {done} is not init's driver_ok=1")
    if wake[0] != init or cex[0] != c:
        fails.append(f"WITNESS: the fork parent {wake[0]} / child exit {cex[0]} are not init {init} / child {c}")
    # SPAWN: the core chain and the witness's four image-11 launches, each named by init's own
    # VL1_CYCLE spawned=1; the ONE refused NR 29 is PM's image-14 use (below).
    launched = sorted(f.get("tid") for t, f in ev.users("VL1_CYCLE") if t == init and f.get("spawned") == "1")
    if len(launched) != LIFE_LAUNCHES or len(set(launched)) != LIFE_LAUNCHES:
        fails.append(f"SPAWN: the witness's launches {launched} are not {LIFE_LAUNCHES} distinct tasks")
    n29 = C.spawns(ev, [(t, "11", "the witness launch") for t in launched], fails, refusals=1)
    d29 = ev.d_at("29")
    err29 = [i for i, x in d29 if "result=handled_err" in x]
    if len(err29) == 1:
        j = err29[0]
        if not dict(d29)[j].endswith(f"result=handled_err code={NR29_REFUSED}"):
            fails.append(f"SPAWN: the NR 29 refusal is not InvalidArgs: {dict(d29)[j]}")
        use = [i for i, x in ev.found["VL1_GRANT_USE "] if "image_id=14 " in x]
        exp = [i for i, _ in ev.found["msg=VL1_PM_SPAWN_REFUSED_EXPECTED "]]
        after = [i for i in exp if i > j]
        if len(exp) != LIFE_FAILED or len(use) != 1 or not after or not (use[0] < j < after[0]):
            fails.append(f"SPAWN: the NR 29 refusal (line {j}) is not PM's refused image-14 use "
                         f"(use {use}; PM's expected refusals {exp}, one per failed handoff "
                         f"expected: {LIFE_FAILED})")
    n12 = C.forks(ev, [(init, c)], fails)
    n16 = C.exits(ev, [c], fails)
    facts.update(nr12=n12, nr16=n16, nr29_ok=n29, nr29_refused=len(err29))
    return fails, facts, owned


ST1_REPLACEMENTS = (("ST1_BACKEND_REPLACE", "9"), ("ST1_CACHE_REPLACE", "8"))


def st1(src):
    ev = evidence(src)
    fails, facts = [], {}
    owned = {"nrs": (6, 12, 16, 31), "nr29_extra": len(ST1_REPLACEMENTS), "nr29_refusals": 0}
    begin = one(ev.users("ST1_BEGIN"), "ST1_BEGIN", fails)
    done = one(ev.users("ST1_WITNESS_DONE"), "ST1_WITNESS_DONE", fails)
    owner = one(ev.users("ST1_OWNER_EXIT"), "ST1_OWNER_EXIT", fails)
    cex = one(ev.users("ST1_CHILD_EXIT"), "ST1_CHILD_EXIT", fails)
    reps = [one(ev.users(tag), tag, fails) for tag, _ in ST1_REPLACEMENTS]
    if None in (begin, done, owner, cex) or None in reps:
        return [f"WITNESS: {x}" for x in fails], facts, owned
    init, c = begin[0], owner[1].get("child")
    facts.update(init=init, owner_child=c)
    if done[0] != init or done[1].get("ok") != "1":
        fails.append(f"WITNESS: ST1_WITNESS_DONE {done} is not init's ok=1")
    if owner[0] != init or cex[0] != c:
        fails.append(f"WITNESS: the owner parent {owner[0]} / child exit {cex[0]} are not init {init} / child {c}")
    # SPAWN: the core chain and the two replacements, each the image its step names, by init's step.
    named = []
    for (tag, image), rec in zip(ST1_REPLACEMENTS, reps):
        if rec[0] != init:
            fails.append(f"SPAWN: {tag} is logged by {rec[0]}, not init {init}")
        named.append((rec[1].get("new_tid"), image, tag))
    n29 = C.spawns(ev, named, fails)
    n12 = C.forks(ev, [(init, c)], fails)
    n16 = C.exits(ev, [c], fails)
    # NR 6: blkcache's one parked call inside the queue step (F18), and any call delivered to a
    # receiver blocked on another CPU, each along a declared route of this storage stack.
    bc = next((f.get("child_tid") for t, f in ev.users("INIT_BLKCACHE_SPAWN_V5_CALL_RETURN") if t == init), None)
    new_blk, new_bc = reps[0][1].get("new_tid"), reps[1][1].get("new_tid")
    blk = [o.get("spawned_tid") for o in ev.records("SPAWN_FROM_MO_OK ")
           if o.get("image_id") == "9" and o.get("spawned_tid") != new_blk]
    if bc is None or len(blk) != 1:
        fails.append(f"PARK: blkcache {bc} or the core chain's block service {blk} is not known")
    caches, blocks = {bc, new_bc} - {None}, set(blk) | {new_blk}
    routes = [Route("client->blkcache", {init, c}, caches, own=True),
              Route("blkcache->block", caches, blocks, own=True)]
    qb = next((i for i, _ in ev.found["msg=ST1_QUEUE_BEGIN "]), None)
    qe = next((i for i, _ in ev.found["msg=ST1_QUEUE "]), None)
    C.nr6_dispositions(ev, fails, parks_allowed=True, rule="PARK")
    ps = C.parks(ev, {bc}, blocks, fails, within=(qb, qe) if qb is not None and qe is not None else (0, -1),
                 servers=caches)
    if len(ps) != 1:
        fails.append(f"PARK: {len(ps)} parked calls, expected exactly blkcache {bc}'s one, in the queue step")
    n6 = C.deliveries(ev, routes, fails)
    # NR 31: PM's one reap of the owner child.
    n31 = C.reaps(ev, 1, fails)
    reaps = [f for t, f in ev.users("PM_ST1_REAP_EXITED_CHILD")]
    if [(f.get("tid"), f.get("sender_tid"), f.get("status")) for f in reaps] != [(c, init, "0")]:
        fails.append(f"REAP: PM reaps {[(f.get('tid'), f.get('status')) for f in reaps]}, expected exactly the owner "
                     f"child {c} for init, status 0")
    facts.update(nr12=n12, nr16=n16, nr29_ok=n29, nr6=len(ev.d("6")), nr31=n31, delivered=n6)
    return fails, facts, owned


VS2_TOUCHED = "0x3a101000"  # L9: the first page of the excluded object X1


def vc3(src):
    """VM-COPYOUT3: the image of deliveries into a sleeping receiver."""
    return vs2(src, parked=True)


def vs2(src, parked=False):
    ev = evidence(src)
    fails, facts = [], {}
    owned = {"nrs": (6, 12, 16, 31), "nr29_extra": 0, "nr29_refusals": 0}
    begin = one(ev.users("VS2_BEGIN"), "VS2_BEGIN", fails)
    done = one(ev.users("VS2_DONE"), "VS2_DONE", fails)
    setup = one(ev.users("VS2_SETUP"), "VS2_SETUP", fails)
    parent = l9 = None
    if not parked:
        parent = one(ev.users("VS2_L8_PARENT"), "VS2_L8_PARENT", fails)
        l9 = one(ev.users("VS2_L9"), "VS2_L9", fails)
    if None in (begin, done, setup) or (not parked and None in (parent, l9)):
        return [f"WITNESS: {x}" for x in fails], facts, owned
    init = begin[0]
    if done[0] != init or done[1].get("ok") != "1":
        fails.append(f"WITNESS: VS2_DONE {done} is not init's ok=1")
    said_by = [x[0] for x in (setup, parent, l9) if x]
    if set(said_by) != {init}:
        fails.append(f"WITNESS: a result line that is not init's ({', '.join(said_by)})")
    named = [f.get("child") for t, f in ev.users("VS2_FORK") if t == init]
    refused = named.count("-1") + len(ev.users("VS2_FORK_RAW"))
    q, g = (parent[1].get("q"), parent[1].get("g")) if parent else (None, None)
    faulted = l9[1].get("child") if l9 else None
    children = [setup[1].get("b")] + ([] if parked else [q]) + [c for c in named if c != "-1"]
    children += [f.get("child") for t, f in ev.users("VS2_L6_FORK") if t == init]
    children += [f.get("v") for t, f in ev.users("VS2_TEARDOWN_ROUND") if t == init]
    # VM-COW-ORDER1: the sibling thread's own forks, inside init's.
    order_fork = "VS2_PARK_FORK" if parked else "VS2_ORDER_FORK"
    sibling, by_sibling = setup[1].get("s"), ev.users(order_fork)
    if any(t != sibling for t, _ in by_sibling):
        fails.append(f"WITNESS: a {order_fork} that is not the sibling {sibling}'s: {by_sibling}")
    theirs = [f.get("child") for _, f in by_sibling]
    grandchildren = [] if parked else [(q, g)]
    every = children + [c for _, c in grandchildren] + theirs
    facts.update(init=init, children=len(every), refused=refused)
    if len(set(every)) != len(every) or None in every or "0" in every or \
            (not parked and faulted not in children):
        fails.append(f"WITNESS: the children {every} (L9's {faulted}) are not distinct tasks")
    C.spawns(ev, [], fails)
    n12 = C.forks(ev, [(init, c) for c in children] + grandchildren + [(sibling, c) for c in theirs], fails, refused=refused)
    n16 = C.exits(ev, [c for c in every if c != faulted], fails)
    # FAULT: L9's child, at the address it was told to touch, and nothing else in the boot.
    faults = [(kv(x).get("tid"), kv(x).get("addr")) for _, x in ev.found["PAGE_FAULT_UNHANDLED "]]
    if faults != ([] if parked else [(faulted, VS2_TOUCHED)]):
        fails.append(f"FAULT: unhandled page faults {faults}, expected " +
                     ("none" if parked else f"exactly L9's child {faulted} at {VS2_TOUCHED}"))
    # NR 31: PM's one successful reap of every child, and its early ones.
    said = [(f.get("tid"), f.get("sender_tid"), f.get("status")) for _, f in ev.users("PM_ST1_REAP_EXITED_CHILD")]
    early = [x for x in said if x[2] == "6"]
    if sorted(x for x in said if x[2] != "6") != sorted((c, init, "0") for c in every) or \
            any(x[0] not in every or x[1] != init for x in early):
        fails.append(f"REAP: PM reaps {said}, expected status 0 exactly once for each of {every}")
    n31 = C.reaps(ev, len(every), fails, early=len(early))
    # NR 6: init's calls to PM, where PM is blocked on the other CPU.
    pm = {t for t, _ in ev.users("PM_ST1_REAP_EXITED_CHILD")}
    C.nr6_dispositions(ev, fails, parks_allowed=False)
    routes = [Route("init->PM", {init}, pm)]
    if parked:
        routes.append(Route("init->sibling", {init}, {sibling}))
    n6 = C.deliveries(ev, routes, fails)
    C.parks(ev, set(), set(), fails, rule="DELIVER")
    facts.update(nr12=n12, nr16=n16, nr31=n31, early=len(early), nr6=n6)
    return fails, facts, owned


def settle_witness(binding):
    """(whether the verified binding is the claimed-receiver witness image, failures): both the
    kernel and the initramfs must carry `nr6-settle-witness`, or neither."""
    if not binding or not binding.startswith("ARTIFACT_BINDING "):
        return None, ["no ARTIFACT_BINDING line to derive the settle witness from"]
    f = kv(binding)
    if f.get("arch") != "riscv64" or f.get("result") != "ok":
        return None, [f"the binding is not a verified riscv64 boot set ({f.get('arch')}, {f.get('result')})"]
    k, i = SETTLE in feats(f.get("kernel_features")), SETTLE in feats(f.get("initramfs_features"))
    if k != i:
        return None, [f"the bound kernel and initramfs disagree on {SETTLE} "
                      f"(kernel={f.get('kernel_features')} initramfs={f.get('initramfs_features')})"]
    return k, []


def refuse_control(binding):
    """VFS-RING1 recovery (nineteenth commit): (whether the verified binding is the refusal control
    image, failures). The control is the claimed-receiver witness built with `nc-nr6-waiter-refuse`
    and nothing else: when either image carries the control's feature, the kernel and the initramfs
    must each carry exactly `vfs-perf-witness`, `nr6-settle-witness` and `nc-nr6-waiter-refuse`."""
    if not binding or not binding.startswith("ARTIFACT_BINDING "):
        return None, ["no ARTIFACT_BINDING line to derive the refusal control from"]
    f = kv(binding)
    if f.get("arch") != "riscv64" or f.get("result") != "ok":
        return None, [f"the binding is not a verified riscv64 boot set ({f.get('arch')}, {f.get('result')})"]
    k, i = feats(f.get("kernel_features")), feats(f.get("initramfs_features"))
    if (REFUSE in k) != (REFUSE in i):
        return None, [f"the bound kernel and initramfs disagree on {REFUSE} "
                      f"(kernel={f.get('kernel_features')} initramfs={f.get('initramfs_features')})"]
    if REFUSE not in k:
        return False, []
    if k != REFUSE_IMAGE or i != REFUSE_IMAGE:
        return None, [f"an image carries {REFUSE} but is not exactly the refusal control "
                      f"{','.join(sorted(REFUSE_IMAGE))} (kernel={f.get('kernel_features')} "
                      f"initramfs={f.get('initramfs_features')})"]
    return True, []


SEAL_RE = re.compile(r"result=(ok|fail) fails=(\d+) b_tid=(\d+) a_tid=(\d+)")


def seal_rule(ev, init, mount_b, refuse, fails):
    """VFS-RING1 recovery (nineteenth commit): init's one VP1_SEAL, well formed and consistent.
    Every image owes result=ok, except the refusal control, whose injected refusals reach the
    clients (`refuse_rule` requires them), so its seal may be result=fail."""
    raw = ev.raw_users("VP1_SEAL")
    if len(raw) != 1:
        fails.append(f"WITNESS: VP1_SEAL: {len(raw)} records, expected exactly 1")
        return
    t, body = raw[0][0], raw[0][1].strip()
    seal = SEAL_RE.fullmatch(body)
    if t != init:
        fails.append(f"WITNESS: VP1_SEAL logged by tid {t}, not init {init}")
    if not seal:
        fails.append(f"WITNESS: VP1_SEAL `{body}` is malformed (want result=ok|fail fails=N b_tid=B a_tid=A)")
        return
    result, n, b_tid = seal.group(1), int(seal.group(2)), seal.group(3)
    if (result == "ok") != (n == 0):
        fails.append(f"WITNESS: VP1_SEAL result={result} with fails={n}: its failure accounting is inconsistent")
    elif result != "ok" and not refuse:
        fails.append(f"WITNESS: VP1_SEAL ('{t}', {kv(body)}) is not init's result=ok")
    if b_tid != mount_b:
        fails.append(f"WITNESS: VP1_SEAL b_tid={b_tid} is not mount B {mount_b}")


FOUND = ("waiter_gone", "receiver_not_claimable", "receiver_blocked")


def refuse_rule(ev, refuse, tasks, settle_t, vfs_eps, fails, facts):
    """VFS-RING1 recovery (nineteenth commit): the refusal control's injected refusal, and only
    there. The control's kernel (`nc-nr6-waiter-refuse`, src/kernel/syscall_split.rs) answers an
    NR 6 whose receiver changed state with the pre-repair WouldBlock: one
    `IPCCALL_QUEUED_SPLIT_ORDERING tid=T endpoint=E reason=waiter_appeared found=F
    result=would_block`, then that call's `IPCCALL_QUEUED_SPLIT_REFUSED reason=waiter_ordering
    tid=T endpoint=E ... err=WouldBlock result=ok`; no other kernel prints either. On the control:
    * every such refusal pairs, per task and in that task's program order, with its ordering
      record;
    * each is by one of the benchmark's own `tasks`;
    * at least one is the settle thread's own call to an endpoint VFS's dispatcher receives on,
      refused at found=receiver_not_claimable (the disputed interleaving).
    A control boot without that refusal never exercised it. Any other image owes no such refusal."""
    orders = ev.records_at("IPCCALL_QUEUED_SPLIT_ORDERING ")
    refs = [(i, r) for i, r in ev.records_at("IPCCALL_QUEUED_SPLIT_REFUSED ") if r.get("reason") == "waiter_ordering"]
    if not refuse:
        if orders or refs:
            fails.append(f"REFUSE: {len(orders)} waiter_appeared ordering and {len(refs)} waiter_ordering "
                         f"refusal records on an image that is not the refusal control ({REFUSE})")
        return
    facts["refused"] = len(refs)
    by_tid = {}
    for i, o in orders:
        by_tid.setdefault(o.get("tid"), ([], []))[0].append((i, o))
    for i, r in refs:
        by_tid.setdefault(r.get("tid"), ([], []))[1].append((i, r))
    disputed = 0
    for tid, (os_, rs) in sorted(by_tid.items(), key=lambda kvp: str(kvp[0])):
        if len(os_) != len(rs):
            fails.append(f"REFUSE: tid {tid}: {len(os_)} ordering records for {len(rs)} waiter_ordering refusals")
        if tid not in tasks:
            fails.append(f"REFUSE: tid {tid} is not one of the benchmark's tasks {sorted(tasks)}")
        for k, ((oi, o), (ri, r)) in enumerate(zip(os_, rs)):
            who = f"refusal {k} of tid {tid}"
            nxt = os_[k + 1][0] if k + 1 < len(os_) else ev.n
            if not oi < ri < nxt:
                fails.append(f"REFUSE: {who} does not follow its own ordering record")
            if o.get("endpoint") != r.get("endpoint"):
                fails.append(f"REFUSE: {who} is on endpoint {r.get('endpoint')}, its ordering on {o.get('endpoint')}")
            if (o.get("reason"), o.get("result")) != ("waiter_appeared", "would_block") or o.get("found") not in FOUND:
                fails.append(f"REFUSE: {who}: ordering record {o} is not reason=waiter_appeared result=would_block")
            if (r.get("err"), r.get("result")) != ("WouldBlock", "ok"):
                fails.append(f"REFUSE: {who}: refusal record {r} is not err=WouldBlock result=ok")
            if tid == settle_t and r.get("endpoint") in vfs_eps and o.get("found") == "receiver_not_claimable":
                disputed += 1
    facts["refused_disputed"] = disputed
    if not refs:
        fails.append("REFUSE: no injected waiter_ordering refusal: the refusal control never refused a call")
    elif not disputed:
        fails.append(f"REFUSE: no waiter_ordering refusal of the settle thread {settle_t}'s own call to VFS's "
                     f"dispatcher at found=receiver_not_claimable: the disputed interleaving was not exercised")


def settle_thread(ev, init, taken, fails, facts):
    """VFS-RING1 recovery (eighteenth commit): the claimed-receiver witness's second caller runs
    on a thread its client spawns (crates/yarm-fs-servers/src/fs/ramfs/settle_pair.rs), and that
    thread exits once. Its one NR 16 is owed only by an image verified as `nr6-settle-witness`, and
    only by the thread init names in its unique `VR1_SETTLE_PAIR_SECOND ... thread=T ... spawned=1`
    (a TID is a boot's, never a constant). Returns [T], or [] when it cannot be tied."""
    rec = [f for t, f in ev.users("VR1_SETTLE_PAIR_SECOND") if t == init]
    if len(rec) != 1:
        fails.append(f"SETTLE_EXIT: {len(rec)} VR1_SETTLE_PAIR_SECOND records by init, expected exactly 1")
        return []
    t = rec[0].get("thread", "")
    if rec[0].get("spawned") != "1" or not t.isdigit() or t == "0":
        fails.append(f"SETTLE_EXIT: VR1_SETTLE_PAIR_SECOND thread={rec[0].get('thread')} "
                     f"spawned={rec[0].get('spawned')}, expected a spawned thread's TID")
        return []
    if t in taken:
        fails.append(f"SETTLE_EXIT: the settle thread {t} is also one of init's tasks {sorted(taken)}")
        return []
    facts["settle_thread"] = t
    return [t]


def perf(src, settle=False, refuse=False):
    ev = evidence(src)
    fails, facts = [], {}
    begin = one(ev.users("VP1_BEGIN"), "VP1_BEGIN", fails)
    seal = one(ev.users("VP1_SEAL"), "VP1_SEAL", fails)
    mb = one(ev.users("VP1_MOUNT_B"), "VP1_MOUNT_B", fails)
    clients = ev.users("VP1_CLIENT")
    # VFS-SESSION1: the clients init's witnesses start and let exit; VFS-RING1: the queue-pair
    # witness's owner-exit client and its one fork (a client forks; the child exits). Named before
    # any WITNESS return, so a boot whose witness failed still declares the spawns init made and a
    # census failure stays attributed to the witness (RISCV-CENSUS2).
    init = begin[0] if begin is not None else None
    d_exit = [f.get("x_tid") for t, f in ev.users("VS1_D_EXIT") if t == init]
    exited = [f.get(k) for t, f in ev.users("VS1_ABANDON") if t == init and f.get("mode") == "exit"
              for k in ("x_tid", "y_tid")]
    exited += d_exit
    exited += [f.get("x_tid") for t, f in ev.users("VR1_EXIT") if t == init]
    owned = {"nrs": (6, 12, 16), "nr29_extra": PERF_SPAWNS + len(exited), "nr29_refusals": 0}
    if None in (begin, seal, mb):
        return [f"WITNESS: {x}" for x in fails], facts, owned
    a_tid, b_tid = begin[1].get("a_tid"), mb[1].get("tid")
    seal_rule(ev, init, b_tid, refuse, fails)
    if mb[0] != init or mb[1].get("status") != "0":
        fails.append(f"WITNESS: VP1_MOUNT_B {mb} is not init's status=0")
    tids = [b_tid] + [f.get("tid") for t, f in clients if t == init]
    facts.update(init=init, spawned=",".join(str(x) for x in tids))
    if len(tids) != PERF_SPAWNS or len(set(tids)) != PERF_SPAWNS:
        fails.append(f"SPAWN: init named {tids}, expected mount B and three distinct clients")
    if None in exited or len(set(exited)) != len(exited) or set(exited) & set(tids):
        fails.append(f"SPAWN: init named exited clients {exited}, expected distinct new clients")
    named = [(b_tid, "11", "mount B")] + [(t, "11", "client") for t in tids[1:]] + \
            [(t, "11", "exited client") for t in exited]
    n29 = C.spawns(ev, named, fails)
    if [o.get("image_id") for o in ev.records("SPAWN_FROM_MO_OK ") if o.get("spawned_tid") == a_tid] != ["11"]:
        fails.append(f"SPAWN: VP1_BEGIN a_tid={a_tid} is not the core chain's one image-11 ramfs")
    # FORK: VFS-RING1's one fork, by the client that logged it, of the child it names.
    ring_forks = ev.users("VR1_FORK_PARENT")
    fork_children = []
    if not ring_forks:
        C.forks(ev, [], fails, rule="FORK/EXIT")
    else:
        if len(ring_forks) != 1:
            fails.append(f"FORK: {len(ring_forks)} VR1_FORK_PARENT lines, expected 1")
        parent, child = ring_forks[0][0], ring_forks[0][1].get("child")
        if parent not in tids:
            fails.append(f"FORK: the forking task {parent} is not one of init's clients {tids}")
        C.forks(ev, [(parent, child)], fails)
        fork_children = [child]
    settle_t = (settle_thread(ev, init, set(tids) | set(exited) | set(fork_children), fails, facts)
                if settle else [])
    # EXIT: one NR 16 per exited client, the fork child and (settle witness image) the settle thread.
    C.exits(ev, exited + fork_children + settle_t, fails, rule="FORK/EXIT",
            owner_rule={t: "SETTLE_EXIT" for t in settle_t})
    # NR 6: deliveries along the VFS routes and the direct witness's own route (init, or a client
    # VS1_D_EXIT names, calling mount B on its own endpoint); one park by a VFS thread on a backend's
    # own endpoint per full-queue repetition (VS1_FULL_D part=1; NR 6 has no send timeout, F18).
    vfs_tid, lanes = vfs_topology(ev, fails, bool(ev.d("6") or ev.records("IPCCALL_DELIVER_SPLIT_OK ")
                                                   or ev.records("IPCCALL_PARK_SPLIT_PUBLISHED ")))
    callers = {init} | set(tids[1:]) | set(exited) | set(fork_children) | set(settle_t)
    routes = vfs_routes(vfs_tid, lanes, callers, {a_tid, b_tid})
    routes.append(Route("direct->mount B", {init} | set(d_exit), {b_tid}, own=True))
    C.nr6_dispositions(ev, fails, parks_allowed=True)
    n6 = C.deliveries(ev, routes, fails)
    full_reps = [f for t, f in ev.users("VS1_FULL_D") if t == init and f.get("part") == "1"]
    ps = C.parks(ev, set(lanes) | ({vfs_tid} if vfs_tid else set()), {a_tid, b_tid}, fails, rule="DELIVER",
                 servers={vfs_tid} - {None})
    if len(ps) != len(full_reps):
        fails.append(f"DELIVER: {len(ps)} parked calls for {len(full_reps)} full-queue repetitions, expected one each")
    vfs_eps = ev.recv.get(vfs_tid, set()) if vfs_tid else set()
    refuse_rule(ev, refuse, {init} | set(tids) | set(exited) | set(fork_children) | set(settle_t),
                settle_t[0] if settle_t else None, vfs_eps, fails, facts)
    facts.update(nr29_ok=n29, nr6=len(ev.d("6")), delivered=n6, exited=",".join(exited) or "-", parks=len(ps),
                 settle_witness=int(bool(settle)))
    return fails, facts, owned


def mount_grader():
    spec = importlib.util.spec_from_file_location(
        "grade_vfs_mount_witness", os.path.join(HERE, "grade-vfs-mount-witness.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def mount(lines):
    # `want_wide` only selects the witness grader's own SENDER / WIDTH rules, which stay that
    # grader's: the core smoke keeps CORE, IDENTITY and BYTES only.
    g = mount_grader()
    fails, facts = g.grade(lines, 0, False)
    kept = [f for f in fails if f.split(":", 1)[0] in MOUNT_RULES]
    if any(x for x in lines if "VFS_MOUNT_REGISTER_RAMFS_OK" in x):
        kept.append("REGISTRATION: the ordinary VFS_MOUNT_REGISTER_RAMFS_OK appears in a mount-witness "
                    "image, whose init registers /ram only through the authorized path")
    return kept, facts


# What each image's census owns beyond the generic retired set, for a workload whose obligations
# need no log (`core`, `vfs-mount-witness`: nothing).
STATIC = {"core": {"nrs": (), "nr29_extra": 0, "nr29_refusals": 0},
          MOUNT: {"nrs": (), "nr29_extra": 0, "nr29_refusals": 0}}


def census(path, workload, binding):
    """RISCV-CENSUS2: the census's one call. Grades `workload`'s obligations on the log and prints
    them, then prints `RISCV_WORKLOAD_CENSUS workload=W nr29_extra=N nr29_refusals=R nrs=a,b,…`:
    the NR 29 dispatches the workload adds to the core chain's five (refusals included), and the
    dispatch classes beyond the generic retired set that the shell may count for this image, each
    already tied to its own task here. Exit 0, 1 when an obligation failed, 2 for a workload that
    does not exist.
    The workload is the one the verified binding derives (`profile`); a caller never overrides it.
    A binding that derives another workload, or none, fails here too (the smoke has already failed
    the boot on it). Only the core census may run without a binding line: it owes nothing beyond
    the generic retired set."""
    if workload not in STATIC and workload not in (FD, LIFE, ST1, PERF, VS2, VC3):
        print(f"[fail] RISCV-STRICT1: no obligations are declared for workload '{workload}'")
        return 2
    if binding or workload != "core":
        derived, f = profile(binding)
        if derived != workload:
            for x in f:
                print(f"[fail] RISC-V {workload} obligation: BINDING: {x}")
            print(f"[fail] RISC-V {workload} obligation: BINDING: the verified binding derives workload "
                  f"{derived or 'none'}, not {workload}")
            own = STATIC.get(workload, {"nrs": (), "nr29_extra": 0, "nr29_refusals": 0})
            print(f"RISCV_WORKLOAD_CENSUS workload={workload} nr29_extra={own['nr29_extra']} "
                  f"nr29_refusals={own['nr29_refusals']} nrs=none")
            return 1
    if workload in STATIC:
        own, rc = STATIC[workload], 0
    elif workload in (FD, LIFE, ST1, VS2, VC3):
        fails, facts, own = {FD: fd, LIFE: life, ST1: st1, VS2: vs2, VC3: vc3}[workload](path)
        rc = report(workload, fails, facts)
    elif workload == PERF:
        settle, f = settle_witness(binding)
        refuse, g = refuse_control(binding)
        if settle is None or refuse is None:
            own = {"nrs": (6, 12, 16), "nr29_extra": PERF_SPAWNS, "nr29_refusals": 0}
            rc = report(PERF, f + g, {})
        else:
            fails, facts, own = perf(path, settle, refuse)
            rc = report(PERF, fails, facts)
    print(f"RISCV_WORKLOAD_CENSUS workload={workload} nr29_extra={own['nr29_extra']} "
          f"nr29_refusals={own['nr29_refusals']} nrs={','.join(str(n) for n in own['nrs']) or 'none'}")
    return rc


def report(kind, fails, facts):
    for f in fails:
        print(f"[fail] RISC-V {kind} obligation: {f}")
    extra = " ".join(f"{k}={v}" for k, v in sorted(facts.items()) if not isinstance(v, dict))
    print(f"RISCV_WORKLOAD_OBLIGATIONS workload={kind} result={'ok' if not fails else 'fail'} "
          f"fails={len(fails)} {extra}".rstrip())
    return 0 if not fails else 1


# ---------------------------------------------------------------------------------------------
# Self-test

def _fd_synthetic():
    D = DISPATCH
    u = lambda tid, m: f"USER_LOG tid={tid} msg={m}"
    L = [f"SPAWN_FROM_MO_OK image_id={i} spawned_tid={t}" for i, t in
         ((7, 10003), (8, 10004), (9, 10005), (11, 10006))]
    L += [u(1, "INIT_RAMFS_SPAWN_OK child_tid=10006 send_cap=4295098384 prefix=/ram"),
          u(1, "VC1C_BEGIN tid_a=10006"),
          "SPAWN_FROM_MO_OK image_id=11 spawned_tid=10007",
          u(1, "VC1C_SECOND_RAMFS tid_b=10007 init_local_backend=4295032849 mount_status=0 reason=reply"),
          u(10008, "VC1C_THREAD_EXIT"),
          "EXIT_TASK_CLAIM_RETIRED tid=10008 asid=1 pid=1 code=0 token=1 caller_records=0 replier_records=0 links=0 joiners=0 server_death=0",
          "EXIT_TASK_SYSCALL_DISPATCHED nr=16 tid=10008 asid=1 target=self result=ok",
          "EXIT_TASK_LIFECYCLE_TRANSITION tid=10008 asid=1 syscall_returns=0 result=ok",
          "QUEUE_ADVANCING_DISPATCH_DEFERRED reason=exit_current_task_switch_required tid=10008 cpu=1",
          f"{D}nr=16 cpu=1 result=queue_advance_committed outgoing=10008 captured=0 committed=0 a0=0",
          u(1, "VC1C_THREAD tid=10008 fd=3 thread_read=1 main_read_after_exit=1 main_close=0"),
          "FORK_TXN_COMMITTED parent_tid=1 child_tid=10009 parent_asid=1 child_asid=12 cpu=1 inherited_caps=18 wp_runs=2",
          f"{D}nr=12 cpu=0 result=ok",
          "RISCV_SPLIT_FINALIZE_OK nr=12 result=ok",
          u(10009, "VC1C_CHILD_EXIT closed=0"),
          "EXIT_TASK_CLAIM_RETIRED tid=10009 asid=12 pid=10009 code=0 token=2 caller_records=0 replier_records=0 links=0 joiners=0 server_death=0",
          "EXIT_TASK_SYSCALL_DISPATCHED nr=16 tid=10009 asid=12 target=self result=ok",
          "EXIT_TASK_LIFECYCLE_TRANSITION tid=10009 asid=12 syscall_returns=0 result=ok",
          "QUEUE_ADVANCING_DISPATCH_DEFERRED reason=exit_current_task_switch_required tid=10009 cpu=1",
          f"{D}nr=16 cpu=1 result=queue_advance_committed outgoing=10009 captured=0 committed=0 a0=0",
          u(1, "VC1C_FORK_PARENT child=10009 open_b_before=1 open_b_after_child_exit=1 parent_read_after=1 parent_closed=3"),
          "SPAWN_FROM_MO_OK image_id=12 spawned_tid=10010",
          u(1, "VC1C_FD_WITNESS_SEAL result=ok fails=0 tid_a=10006 tid_b=10007")]
    return L


def _life_synthetic():
    D = DISPATCH
    u = lambda tid, m: f"USER_LOG tid={tid} msg={m}"
    L = []
    for i, t in ((7, 10003), (8, 10004), (9, 10005), (11, 10006), (12, 10007)):
        L += [f"SPAWN_FROM_MO_OK image_id={i} spawned_tid={t}", f"{D}nr=29 cpu=0 result=ok"]
    L.append(u(1, "VL1_BEGIN success_cycles=3 fixture_len=300"))
    for lab, t in (("success_1", 10010), ("success_2", 10011), ("success_3", 10012)):
        L += [f"SPAWN_FROM_MO_OK image_id=11 spawned_tid={t}", f"{D}nr=29 cpu=0 result=ok",
              u(1, f"VL1_CYCLE label={lab} image_id=11 spawned=1 tid={t}")]
    for lab in ("hop1_undelivered", "hop1_rejected", "hop2_undelivered", "hop2_rejected"):
        L += [u(3, "VL1_PM_SPAWN_REFUSED_EXPECTED image_id=14 err=Malformed"),
              u(1, f"VL1_CYCLE label={lab} image_id=14 spawned=0 tid=0")]
    L += ["VL1_GRANT_USE tid=3 image_id=14 cap=5 mo_id=40 cap_refcount=1 map_refcount=0",
          f"{D}nr=29 cpu=0 result=handled_err code=2",
          u(3, "VL1_PM_SPAWN_REFUSED_EXPECTED image_id=14 err=InvalidArgs"),
          u(1, "VL1_CYCLE label=nr29_refused image_id=14 spawned=0 tid=0"),
          "FORK_TXN_COMMITTED parent_tid=1 child_tid=10016 parent_asid=1 child_asid=14 cpu=1 inherited_caps=20 wp_runs=2",
          f"{D}nr=12 cpu=0 result=ok",
          "RISCV_SPLIT_FINALIZE_OK nr=12 result=ok",
          u(10016, "VL1_CHILD_EXIT holding=1"),
          "EXIT_TASK_SYSCALL_DISPATCHED nr=16 tid=10016 asid=14 target=self result=ok",
          "EXIT_TASK_CLAIM_RETIRED tid=10016 asid=14 pid=10016 code=0 token=1 caller_records=0 replier_records=0 links=0 joiners=0 server_death=0",
          "EXIT_TASK_LIFECYCLE_TRANSITION tid=10016 asid=14 syscall_returns=0 result=ok",
          "QUEUE_ADVANCING_DISPATCH_DEFERRED reason=exit_current_task_switch_required tid=10016 cpu=1",
          f"{D}nr=16 cpu=1 result=queue_advance_committed outgoing=10016 captured=0 committed=0 a0=0",
          u(1, "VL1_FORK_PARENT_WAKE child=10016 slept=1"),
          "SPAWN_FROM_MO_OK image_id=11 spawned_tid=10017", f"{D}nr=29 cpu=0 result=ok",
          u(1, "VL1_CYCLE label=after image_id=11 spawned=1 tid=10017"),
          u(1, "VL1_WITNESS_DONE driver_ok=1")]
    return L


def _st1_synthetic():
    D = DISPATCH
    u = lambda tid, m: f"USER_LOG tid={tid} msg={m}"
    L = []
    for i, t in ((7, 10003), (8, 10004), (9, 10005), (11, 10006), (12, 10007)):
        L += [f"SPAWN_FROM_MO_OK image_id={i} spawned_tid={t}", f"{D}nr=29 cpu=0 result=ok"]
    L += ["D2_RECV_WAITER_PUBLISH endpoint=18 tid=10005 asid=5 recv_cap=4295032850",
          "D2_RECV_WAITER_PUBLISH endpoint=15 tid=10004 asid=4 recv_cap=4295032849"]
    L += [u(1, "ST1_BEGIN blkcache_admin=1 virtio_admin=1"),
          "SPAWN_FROM_MO_OK image_id=9 spawned_tid=10008", f"{D}nr=29 cpu=1 result=ok",
          u(1, "ST1_BACKEND_REPLACE new_tid=10008 f_status=TimedOut replaced=1 admin=1 seeded=1 g_status=Ok "
               "g_from_new_device=1 h_status=Ok h_from_new_device=1"),
          "SPAWN_FROM_MO_OK image_id=8 spawned_tid=10009", f"{D}nr=29 cpu=0 result=ok",
          u(1, "ST1_CACHE_REPLACE new_tid=10009 registered=1 admin=1 old_at_new=Stale epochs_differ=1 "
               "new_status=Ok new_data_ok=1"),
          u(1, "ST1_OWNER_EXIT_BEGIN"),
          "FORK_TXN_COMMITTED parent_tid=1 child_tid=10010 parent_asid=1 child_asid=14 cpu=1 inherited_caps=20 wp_runs=2",
          f"{D}nr=12 cpu=0 result=ok",
          "RISCV_SPLIT_FINALIZE_OK nr=12 result=ok",
          u(10010, "ST1_CHILD_EXIT registered=1 sent=1 forwarded=1 request_outstanding=1"),
          "EXIT_TASK_SYSCALL_DISPATCHED nr=16 tid=10010 asid=14 target=self result=ok",
          "EXIT_TASK_CLAIM_RETIRED tid=10010 asid=14 pid=10010 code=0 token=1 caller_records=1 replier_records=0 links=0 joiners=0 server_death=0",
          "EXIT_TASK_LIFECYCLE_TRANSITION tid=10010 asid=14 syscall_returns=0 result=ok",
          "QUEUE_ADVANCING_DISPATCH_DEFERRED reason=exit_current_task_switch_required tid=10010 cpu=1",
          f"{D}nr=16 cpu=1 result=queue_advance_committed outgoing=10010 captured=0 committed=0 a0=0",
          f"{D}nr=31 cpu=0 result=ok", "RISCV_SPLIT_FINALIZE_OK nr=31 result=ok",
          u(3, "PM_ST1_REAP_EXITED_CHILD tid=10010 sender_tid=1 status=0"),
          u(1, "ST1_OWNER_EXIT child=10010 after_status=Ok reap_status=0"),
          u(1, "ST1_WITNESS_DONE ok=1")]
    q = L.index(u(1, "ST1_OWNER_EXIT_BEGIN"))
    L[q:q] = [u(1, "INIT_BLKCACHE_SPAWN_V5_CALL_RETURN ok=1 child_tid=10004"),
              u(1, "ST1_QUEUE_BEGIN delay_ms=2520"),
              "IPCCALL_PARK_SPLIT_PUBLISHED tid=10004 endpoint=18 endpoint_generation=1 reply_cap=9 record_index=4 "
              "record_generation=1 result=blocking_publication_pending",
              f"{D}nr=6 cpu=0 result=post_work_committed finalized=0",
              u(1, "ST1_QUEUE c_status=TimedOut flood_sent=8 flood_err=TimedOut d_status=Ok d_data_ok=1 d_ms=1518")]
    return L


def _exit_records(tid, cpu):
    """The kernel's own records of `tid`'s one exit (code 0), deferred on `cpu`."""
    return [f"EXIT_TASK_CLAIM_RETIRED tid={tid} asid=14 pid={tid} code=0 token=1 caller_records=0",
            f"EXIT_TASK_SYSCALL_DISPATCHED nr=16 tid={tid} asid=14 target=self result=ok",
            f"EXIT_TASK_LIFECYCLE_TRANSITION tid={tid} asid=14 syscall_returns=0 result=ok",
            f"QUEUE_ADVANCING_DISPATCH_DEFERRED reason=exit_current_task_switch_required tid={tid} cpu={cpu}"]


def _perf_synthetic():
    D = DISPATCH
    u = lambda tid, m: f"USER_LOG tid={tid} msg={m}"
    L = []
    for i, t in ((7, 10003), (8, 10004), (9, 10005), (11, 10006), (12, 10007)):
        L += [f"SPAWN_FROM_MO_OK image_id={i} spawned_tid={t}", f"{D}nr=29 cpu=0 result=ok"]
    L += [u(10002, "VFS_SRV_ENTRY"), "D2_RECV_WAITER_PUBLISH endpoint=4 tid=10002 asid=3 recv_cap=4295032836",
          "D2_RECV_WAITER_PUBLISH endpoint=21 tid=10008 asid=9 recv_cap=4295032837",
          u(1, "VP1_BEGIN a_tid=10006 clients=3"),
          "SPAWN_FROM_MO_OK image_id=11 spawned_tid=10008", f"{D}nr=29 cpu=1 result=ok",
          u(1, "VP1_MOUNT_B tid=10008 status=0 reason=reply")]
    for i, t in enumerate((10009, 10010, 10011)):
        L += [f"SPAWN_FROM_MO_OK image_id=11 spawned_tid={t}", f"{D}nr=29 cpu=0 result=ok",
              u(1, f"VP1_CLIENT idx={i} tid={t} send_cap=6555{i} setup_sent=1")]
    L += ["IPCCALL_DELIVER_SPLIT_OK tid=10009 endpoint=4 waiter_tid=10002 reply_cap=65563 record_index=1 "
          "record_generation=9 len=50 result=ok", f"{D}nr=6 cpu=0 result=post_work_committed finalized=1",
          "REPLY_CAP_RANK_SEAM_BEGIN waiter_tid=10002 reply_index=1 reply_gen=9",
          "DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap result=ok",
          u(1, "VP1_SEAL result=ok fails=0 b_tid=10008 a_tid=10006")]
    return L


def _adversarial(pg, vs, sg, rf, se, T):
    """RISCV-CENSUS2 §8: each defect is rejected for its intended reason, each legitimate shape is
    accepted. Returns the number of cases."""
    import contextlib
    import io
    import tempfile
    n = 0
    D = DISPATCH

    def why(got, reason, case):
        nonlocal n
        fails = got[0]
        if reason is None:
            assert not fails, (case, fails)
        else:
            assert any(reason in f for f in fails), (case, reason, fails)
        n += 1

    def at(base, pat, old, new):
        """`base` with its one line containing `pat` changed by replacing `old` with `new`."""
        x = list(base)
        j = [i for i, y in enumerate(x) if pat in y]
        assert len(j) == 1 and old in x[j[0]], (pat, old, j)
        x[j[0]] = x[j[0]].replace(old, new)
        return x
    dl = next(y for y in pg if y.startswith("IPCCALL_DELIVER_SPLIT_OK "))
    seam = next(y for y in pg if y.startswith("REPLY_CAP_RANK_SEAM_BEGIN "))
    done = "DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap result=ok"
    fin1 = f"{D}nr=6 cpu=0 result=post_work_committed finalized=1"
    body, seal = pg[:-1], pg[-1]

    # Right totals, wrong identity: the class counts the shell sums are unchanged by each mutation.
    why(perf(at(pg, "IPCCALL_DELIVER_SPLIT_OK tid=10009", "tid=10009", "tid=10007")),
        "DELIVER: delivery 0 (10007 -> 10002 on 4) is on no declared route (client->VFS: caller not in", "wrong caller")
    why(perf(at(pg, "waiter_tid=10002 reply_cap", "waiter_tid=10002", "waiter_tid=10003")),
        "client->VFS: receiver not in", "wrong receiver")
    why(perf(at(pg, "IPCCALL_DELIVER_SPLIT_OK tid=10009", "endpoint=4 ", "endpoint=21 ")),
        "client->VFS: endpoint 21 is not one 10002 receives on", "wrong endpoint (mount B's)")
    why(perf(at(pg, "IPCCALL_DELIVER_SPLIT_OK tid=10009", "record_generation=9", "record_generation=8")),
        "DELIVER: delivery 0 (10009 -> 10002 on 4): 0 reply-cap executions for its record 1/8", "wrong generation")
    why(perf(at(pg, "IPCCALL_DELIVER_SPLIT_OK tid=10009", "record_index=1", "record_index=2")),
        "0 reply-cap executions for its record 2/9", "wrong record index")
    why(perf(body + [dl, fin1, seam, done, seal]),
        "DELIVER: delivery records [('10002', '1', '9')] are not distinct", "duplicate delivery of one record")
    why(perf(body + [seam, done, seal]), "2 reply-cap executions",
        "duplicate reply")
    # VM-COPYOUT3: the delivery is reported once it is made, so its execution is printed before it.
    first = [y for y in body if y not in (dl, seam, done)]
    at_dl = body.index(dl)
    made = first[:at_dl] + [seam, done, dl] + first[at_dl:] + [seal]
    why(perf(made), None, "a delivery reported after its reply cap was made")
    why(perf(made[:-1] + [seam, done, seal]), "2 reply-cap executions", "a reply cap made again after its report")
    why(perf([seam, done] + made), "2 reply-cap executions", "a reply cap made twice before its report")
    why(perf([y for y in made if y not in (seam, done)]), "0 reply-cap executions", "a report without its reply cap")
    why(perf([y for y in pg if y not in (seam, done)]), "0 reply-cap executions", "missing reply")
    why(perf(body + [fin1, seal]), "DELIVER: 2 NR 6 `finalized=1` dispatches for 1 IPCCALL_DELIVER_SPLIT_OK",
        "a dispatch with no delivery of its own")
    why(perf([y for y in pg if y != done]), "DELIVER: 1 reply-cap executions, 0 finished ok", "a reply that did not finish")
    why(perf(at(pg, "IPCCALL_DELIVER_SPLIT_OK", "result=ok", "result=fail")), "is not result=ok", "a failed delivery")
    nr16 = f"{D}nr=16 cpu=0 result=queue_advance_committed outgoing=10031 captured=0 committed=0 a0=0"
    why(perf([y for y in vs if y != nr16]), "FORK/EXIT: NR 16 dispatches by", "missing exit")
    why(perf(vs[:-1] + [nr16, vs[-1]]), "FORK/EXIT: tid 10031 has 2 NR 16 dispatches", "duplicate exit")
    why(perf(at(vs, nr16, "outgoing=10031", "outgoing=10009")),
        "FORK/EXIT: tid 10031 has 0 NR 16 dispatches", "an exit by an unrelated task at the right total")
    why(perf(at(vs, nr16, "nr=16", "nr=3")), "FORK/EXIT: tid 10031 has 0 NR 16 dispatches",
        "the right total with the wrong syscall")
    why(perf([y for y in vs if y != "EXIT_TASK_CLAIM_RETIRED tid=10031 asid=14 pid=10031 code=0 token=1 caller_records=0"]),
        "FORK/EXIT: tid 10031: exit claim []", "an exit dispatch without the task's own exit claim")
    # Lanes: fabricated, wrongly created, and the legitimate dispatcher->lane->backend shapes.
    spawn = "SPAWN_THREAD_SPLIT_OK parent_tid=10002 tid=10020"
    why(perf([y for y in vs if not y.startswith(spawn)]),
        "DELIVER: park 0 (10020 on 21): the parked sender is not one of ['10002']", "a fabricated lane start")
    why(perf(at(vs, spawn, "parent_tid=10002", "parent_tid=1")), "the parked sender is not one of",
        "a lane created by another task")
    why(perf(at(vs, "msg=VFS_LANE_START", "USER_LOG tid=10002", "USER_LOG tid=1")), "the parked sender is not one of",
        "a lane start logged by another task")
    why(perf(vs), None, "a lane started by the dispatcher parking on mount B's own endpoint")
    rams = "D2_RECV_WAITER_PUBLISH endpoint=22 tid=10006 asid=7 recv_cap=4295032838"
    lane_b = ["IPCCALL_DELIVER_SPLIT_OK tid=10020 endpoint=21 waiter_tid=10008 reply_cap=7 record_index=3 "
              "record_generation=40 len=20 result=ok", fin1,
              "REPLY_CAP_RANK_SEAM_BEGIN waiter_tid=10008 reply_index=3 reply_gen=40", done]
    disp_a = ["IPCCALL_DELIVER_SPLIT_OK tid=10002 endpoint=22 waiter_tid=10006 reply_cap=8 record_index=4 "
              "record_generation=41 len=20 result=ok", fin1,
              "REPLY_CAP_RANK_SEAM_BEGIN waiter_tid=10006 reply_index=4 reply_gen=41", done]
    why(perf(vs[:-1] + [rams] + lane_b + disp_a + [vs[-1]]), None,
        "a lane's call to mount B and the dispatcher's own call to ramfs A, each on the backend's endpoint")
    why(perf(vs[:-1] + [rams] + [x.replace("endpoint=21", "endpoint=22") for x in lane_b] + [vs[-1]]),
        "endpoint 22 is not one 10008 receives on",
        "a lane reaching mount B on ramfs A's endpoint")
    why(perf(vs[:-1] + [x.replace("tid=10020 endpoint", "tid=10021 endpoint") for x in lane_b] + [vs[-1]]),
        "caller not in", "a call by a thread that is no lane")
    # Interleaved clients on one endpoint, and independent records printed in another order.
    c2 = dl.replace("tid=10009", "tid=10010").replace("record_index=1 record_generation=9",
                                                      "record_index=2 record_generation=12")
    s2 = "REPLY_CAP_RANK_SEAM_BEGIN waiter_tid=10002 reply_index=2 reply_gen=12"
    why(perf(body[:body.index(dl)] + [dl, c2, fin1, fin1, s2, seam, done, done, seal]), None,
        "two clients interleaved on VFS's endpoint, their replies executed in the other order")
    exits_reordered = list(vs)
    k = exits_reordered.index(nr16)
    exits_reordered[k - 4:k + 1] = [nr16] + list(reversed(exits_reordered[k - 4:k]))
    why(perf(exits_reordered), None, "a task's exit records printed in another order around its dispatch")
    why(perf(body[:body.index(dl)] + [dl, fin1, c2, fin1, s2, seam, done, done, seal]), None,
        "dispatch lines interleaved with the other client's delivery")
    why(perf(body[:body.index(dl)] + [fin1, dl, seam, done, seal]),
        "DELIVER: 1 NR 6 `finalized=1` dispatches for 1 IPCCALL_DELIVER_SPLIT_OK, expected exactly one per delivery, "
        "each after its own", "a dispatch printed before any delivery (no causal route record yet)")
    # A truncated final line is not a record: neither as evidence for nor against the boot.
    ev = Evidence(tags=TAGS, substrings=SUBSTRINGS)
    ev.feed([x + "\n" for x in pg] + [f"{D}nr=16 cpu=0 result=queue_advance_committed outgoing=10099 captured"])
    assert ev.truncated == 1
    why(perf(ev), None, "a cut final dispatch line")
    ev = Evidence(tags=TAGS, substrings=SUBSTRINGS)
    ev.feed([x + "\n" for x in body] + [seal])
    why(perf(ev), "WITNESS: VP1_SEAL: 0 records", "a seal on the cut final line")
    # Storage routes: blkcache's calls to the block service, a client's to blkcache.
    stdl = ["IPCCALL_DELIVER_SPLIT_OK tid=10004 endpoint=18 waiter_tid=10005 reply_cap=9 record_index=7 "
            "record_generation=3 len=50 result=ok", f"{D}nr=6 cpu=1 result=post_work_committed finalized=1",
            "REPLY_CAP_RANK_SEAM_BEGIN waiter_tid=10005 reply_index=7 reply_gen=3", done]
    why(st1(sg + stdl), None, "blkcache's call delivered to the block service on its endpoint")
    why(st1(sg + [x.replace("tid=10004 endpoint", "tid=10010 endpoint") for x in stdl]),
        "blkcache->block: caller not in", "the owner child calling the block service directly")
    why(st1(sg + [x.replace("waiter_tid=10005", "waiter_tid=10006") for x in stdl]),
        "receiver not in", "blkcache's call delivered to another server")
    # Bindings: the workload is the verified binding's, never the caller's.
    bind = ("ARTIFACT_BINDING arch=riscv64 kernel_features={k} initramfs_features={i} result={r}")
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "boot.log")
        with open(path, "w") as fh:
            fh.write("\n".join(pg) + "\n")
        for case, w, b, rc, reason in (
            ("the benchmark on its own binding", PERF, bind.format(k=PERF, i=PERF, r="ok"), 0, None),
            ("a kernel and initramfs that disagree", PERF, bind.format(k=PERF, i="none", r="ok"), 1, "disagree on"),
            ("a failed binding", PERF, bind.format(k=PERF, i=PERF, r="fail"), 1, "not a verified riscv64"),
            ("a malformed binding", PERF, "ARTIFACT_BINDING garbage", 1, "not a verified riscv64"),
            ("no binding for a witness workload", PERF, "", 1, "no ARTIFACT_BINDING line"),
            ("a caller naming core on a benchmark binding", "core", bind.format(k=PERF, i=PERF, r="ok"), 1,
             "derives workload vfs-perf-witness, not core"),
            ("a caller naming the benchmark on a core binding", PERF, bind.format(k="none", i="none", r="ok"), 1,
             "derives workload core, not vfs-perf-witness"),
            ("two witness workloads in one image", PERF, bind.format(k=PERF + "," + FD, i=PERF + "," + FD, r="ok"),
             1, "no one workload's obligations apply"),
            ("an undeclared workload", "vfs-other-witness", bind.format(k=PERF, i=PERF, r="ok"), 2,
             "no obligations are declared"),
            ("a settle feature on the kernel only", PERF,
             bind.format(k=PERF + "," + SETTLE, i=PERF, r="ok"), 1, "disagree on nr6-settle-witness"),
        ):
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                got = census(path, w, b)
            text = out.getvalue()
            assert got == rc and (reason is None or reason in text), (case, got, text)
            assert rc == 2 or "RISCV_WORKLOAD_CENSUS workload=" in text, (case, text)
            assert rc != 1 or "nrs=none" in text or "[fail]" in text, (case, text)
            n += 1
    # A failed witness still declares the spawns init named: the census's NR 29 count is not a
    # second, derived failure (the k2dev3 nc-f16-leak control, RISCV-CENSUS2 replay).
    f, _, own = perf([y for y in vs if "VP1_SEAL" not in y])
    assert own["nr29_extra"] == PERF_SPAWNS + 3 and f and all(x.startswith("WITNESS: ") for x in f), (own, f)
    n += 1
    # Refusal evidence: unauthorized on an ordinary image; owed, and only with its proof, on the
    # control; and never an excuse for an unrelated lifecycle defect on the control.
    refs = [y for y in rf if y.startswith(("IPCCALL_QUEUED_SPLIT_ORDERING ", "IPCCALL_QUEUED_SPLIT_REFUSED "))]
    why(perf(rf, settle=True), "REFUSE: 2 waiter_appeared ordering and 2 waiter_ordering refusal records on an image "
        "that is not the refusal control", "refusal evidence on the ordinary settle witness image")
    why(perf([y for y in rf if y not in refs], settle=True, refuse=True),
        "REFUSE: no injected waiter_ordering refusal", "the refusal control without its injected refusal")
    extra = f"{D}nr=16 cpu=0 result=queue_advance_committed outgoing=10009 captured=0 committed=0 a0=0"
    why(perf(rf[:-1] + [extra, rf[-1]], settle=True, refuse=True), "FORK/EXIT: NR 16 dispatches by",
        "the refusal control with an unrelated extra exit")
    why(perf(rf[:-1] + [dl.replace("tid=10009", "tid=10007"), fin1, seam, done, rf[-1]], settle=True, refuse=True),
        "caller not in", "the refusal control with a delivery on no route")
    why(perf([y for y in rf if not y.startswith("EXIT_TASK_LIFECYCLE_TRANSITION tid=" + T)], settle=True, refuse=True),
        f"SETTLE_EXIT: tid {T}: lifecycle transition []", "the refusal control whose settle thread did not exit cleanly")
    return n


def self_test():
    n = 0

    def expect(ok, got, why):
        nonlocal n
        assert (not got[0]) == ok, (why, got[0])
        n += 1

    # profile derivation
    B = ("ARTIFACT_BINDING arch=riscv64 kernel=k kernel_sha256=x kernel_features={k} "
         "kernel_resolved_features={k} initramfs=i initramfs_sha256=y initramfs_features={i} "
         "initramfs_compile_env=none source=clean:z required=none result={r}")
    wf = "cap-gen-witness,vfs-correct-witness,vfs-fd-witness"
    wm = "cap-gen-witness,vfs-correct-witness,vfs-mount-witness"
    for k, i, r, want in (("none", "none", "ok", "core"), (wf, wf, "ok", FD), (wm, wm, "ok", MOUNT),
                          ("vfs-correct-witness", "vfs-correct-witness", "ok", "core"),
                          ("vfs-correct-witness,vfs-fd-witness", "vfs-correct-witness,vfs-fd-witness", "ok", FD),
                          ("none", wf, "ok", None), (wf, "none", "ok", None),
                          (wf + ",vfs-mount-witness", wf + ",vfs-mount-witness", "ok", None),
                          (wf, wf, "fail", None),
                          (LIFE, LIFE, "ok", LIFE), ("none", LIFE, "ok", None),
                          (LIFE + ",vfs-fd-witness", LIFE + ",vfs-fd-witness", "ok", None),
                          (ST1, ST1, "ok", ST1), (ST1, "none", "ok", None),
                          (ST1 + "," + LIFE, ST1 + "," + LIFE, "ok", None)):
        p, f = profile(B.format(k=k, i=i, r=r))
        assert p == want and bool(f) == (want is None), (k, i, r, p, f)
        n += 1
    assert profile("")[0] is None and profile(B.format(k=wf, i=wf, r="ok").replace("riscv64", "aarch64"))[0] is None
    n += 2

    good = _fd_synthetic()
    expect(True, fd(good), "the fd witness's own obligations")

    def mut(fn):
        x = list(good)
        fn(x)
        return x

    def drop(pat):
        return lambda x: x.remove(next(y for y in x if pat in y))

    def sub(pat, a, b):
        def f(x):
            j = next(i for i, y in enumerate(x) if pat in y)
            x[j] = x[j].replace(a, b)
        return f
    nr16 = f"{DISPATCH}nr=16 cpu=1 result=queue_advance_committed outgoing=10008"
    for why, fn in (
        ("missing second-ramfs spawn", drop("spawned_tid=10007")),
        ("extra spawn", lambda x: x.append("SPAWN_FROM_MO_OK image_id=11 spawned_tid=10011")),
        ("second ramfs is another task", sub("spawned_tid=10007", "10007", "10012")),
        ("unrelated syscall at the same total", sub(nr16, "nr=16", "nr=3")),
        ("fork replaced by another non-switching class", sub(DISPATCH + "nr=12", "nr=12", "nr=13")),
        ("exit of the wrong task", sub(nr16, "outgoing=10008", "outgoing=10005")),
        ("exit captured (would resume a corpse)", sub(nr16, "captured=0", "captured=1")),
        ("exit with another disposition", sub(nr16, "result=queue_advance_committed outgoing=10008 captured=0 committed=0 a0=0", "result=ok")),
        ("fork with a handled error", sub(DISPATCH + "nr=12", "result=ok", "result=handled_err code=3")),
        ("fork by another parent", sub("FORK_TXN_COMMITTED", "parent_tid=1", "parent_tid=10002")),
        ("fork of another child", sub("FORK_TXN_COMMITTED", "child_tid=10009", "child_tid=10011")),
        ("second fork", lambda x: x.append("FORK_TXN_COMMITTED parent_tid=1 child_tid=10011 parent_asid=1 child_asid=13 cpu=0 inherited_caps=18 wp_runs=2")),
        ("exit deferred on another CPU", sub("exit_current_task_switch_required tid=10009", "cpu=1", "cpu=0")),
        ("exit with a non-zero code", sub("EXIT_TASK_CLAIM_RETIRED tid=10008", "code=0", "code=1")),
        ("exit never reached its lifecycle transition", drop("EXIT_TASK_LIFECYCLE_TRANSITION tid=10009")),
        ("duplicate exit dispatch", lambda x: x.append(x[[i for i, y in enumerate(x) if nr16 in y][0]])),
        ("thread exit logged by another task", sub("msg=VC1C_THREAD_EXIT", "tid=10008", "tid=10009")),
        ("second ramfs mount refused", sub("VC1C_SECOND_RAMFS", "mount_status=0", "mount_status=4")),
        ("not an fd-witness boot", lambda x: x.__delitem__(slice(0, len(x)))),
    ):
        expect(False, fd(mut(fn)), why)

    # VFS-RING1 recovery: the fd workload's NR 6 deliveries to VFS's dispatcher.
    deliver = ["USER_LOG tid=10002 msg=VFS_SRV_ENTRY",
               "D2_RECV_WAITER_PUBLISH endpoint=10 tid=10002 asid=6 recv_cap=4295032832",
               "IPCCALL_DELIVER_SPLIT_OK tid=10009 endpoint=10 waiter_tid=10002 reply_cap=7 record_index=1 "
               "record_generation=151 len=43 result=ok",
               f"{DISPATCH}nr=6 cpu=1 result=post_work_committed finalized=1",
               "REPLY_CAP_RANK_SEAM_BEGIN waiter_tid=10002 reply_index=1 reply_gen=151",
               "DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap result=ok"]
    expect(True, fd(good + deliver), "one delivery by the fork child")
    expect(True, fd(good + [x.replace("tid=10009 endpoint", "tid=1 endpoint") for x in deliver]),
           "one delivery by init")
    dl = good + deliver
    for why, fn in (
        ("a delivery by a task outside the workload", sub("IPCCALL_DELIVER_SPLIT_OK", "tid=10009 ", "tid=10006 ")),
        ("a delivery to an endpoint VFS does not receive on", sub("IPCCALL_DELIVER_SPLIT_OK", "endpoint=10", "endpoint=21")),
        ("a delivery to another receiver", sub("IPCCALL_DELIVER_SPLIT_OK", "waiter_tid=10002", "waiter_tid=10007")),
        ("a dispatch without a delivery", lambda x: x.remove(next(y for y in x if "IPCCALL_DELIVER_SPLIT_OK" in y))),
        ("a duplicate dispatch for one delivery", lambda x: x.append(f"{DISPATCH}nr=6 cpu=0 result=post_work_committed finalized=1")),
        ("an unfinalized NR 6", sub(DISPATCH + "nr=6", "finalized=1", "finalized=0")),
        ("no reply-cap execution for the record", drop("REPLY_CAP_RANK_SEAM_BEGIN")),
        ("a reply-cap execution that failed", sub("DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap", "result=ok", "result=fail")),
        ("VFS's dispatcher unknown", drop("msg=VFS_SRV_ENTRY")),
    ):
        x = list(dl)
        fn(x)
        expect(False, fd(x), why)

    # VFS-RING1 recovery (twentieth commit): a VFS lane the dispatcher started, forwarding to a
    # RAMFS backend (ramfs A 10006 on 21, ramfs B 10007 on 24) on that backend's own endpoint.
    lane_id = ["USER_LOG tid=10002 msg=VFS_SRV_ENTRY",
               "D2_RECV_WAITER_PUBLISH endpoint=10 tid=10002 asid=6 recv_cap=4295032832",
               "D2_RECV_WAITER_PUBLISH endpoint=21 tid=10006 asid=7 recv_cap=4295032832",
               "D2_RECV_WAITER_PUBLISH endpoint=24 tid=10007 asid=11 recv_cap=4295032832",
               "SPAWN_THREAD_SPLIT_OK parent_tid=10002 tid=10020 entry=0x40ee08 stack=0x46a020 tls=0x49a030 result=ok",
               "USER_LOG tid=10002 msg=VFS_LANE_START lane=0 tid=10020 reply_ep=4295032833 instance=0"]
    lane_dl = ["IPCCALL_DELIVER_SPLIT_OK tid=10020 endpoint=24 waiter_tid=10007 reply_cap=4295032843 "
               "record_index=2 record_generation=154 len=34 result=ok",
               f"{DISPATCH}nr=6 cpu=1 result=post_work_committed finalized=1",
               "REPLY_CAP_RANK_SEAM_BEGIN waiter_tid=10007 reply_index=2 reply_gen=154",
               "DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap result=ok"]
    ln = good + lane_id + lane_dl
    expect(True, fd(ln), "a VFS lane's delivery to ramfs B on its own endpoint")
    _, facts, _ = fd(ln)
    assert facts.get("nr6") == 1, facts
    to_a = [x.replace("endpoint=24 waiter_tid=10007", "endpoint=21 waiter_tid=10006")
             .replace("waiter_tid=10007 reply_index", "waiter_tid=10006 reply_index") for x in lane_dl]
    expect(True, fd(good + lane_id + to_a), "a VFS lane's delivery to ramfs A on its own endpoint")
    both = good + lane_id + deliver[2:] + lane_dl
    expect(True, fd(both), "a client's delivery to VFS and a lane's to ramfs B in one boot")
    assert fd(both)[1].get("nr6") == 2

    def lmut(fn, base=None):
        x = list(base or ln)
        fn(x)
        return x
    spawn_line, start_line = lane_id[4], lane_id[5]
    for why, fn in (
        ("a lane without its VFS_LANE_START", drop("msg=VFS_LANE_START")),
        ("a lane without its thread creation", drop("SPAWN_THREAD_SPLIT_OK")),
        ("a lane created by another task", sub("SPAWN_THREAD_SPLIT_OK", "parent_tid=10002", "parent_tid=1")),
        ("a lane whose creation failed", sub("SPAWN_THREAD_SPLIT_OK", "result=ok", "result=fail")),
        ("a lane start logged by another task", sub("msg=VFS_LANE_START", "USER_LOG tid=10002 ", "USER_LOG tid=10020 ")),
        ("a lane started twice", lambda x: x.insert(x.index(start_line), start_line)),
        ("a lane created twice", lambda x: x.insert(x.index(spawn_line), spawn_line)),
        ("a lane created after its delivery", lambda x: [x.remove(spawn_line), x.append(spawn_line)]),
        ("a lane delivering to VFS's dispatcher", sub("IPCCALL_DELIVER_SPLIT_OK", "endpoint=24 waiter_tid=10007",
                                                      "endpoint=10 waiter_tid=10002")),
        ("a lane delivering to a server that is not a RAMFS backend",
         sub("IPCCALL_DELIVER_SPLIT_OK", "waiter_tid=10007", "waiter_tid=10005")),
        ("ramfs B reached on ramfs A's endpoint (cross-backend substitution)",
         sub("IPCCALL_DELIVER_SPLIT_OK", "endpoint=24 ", "endpoint=21 ")),
        ("ramfs A reached on ramfs B's endpoint (cross-backend substitution)",
         lambda x: [sub("IPCCALL_DELIVER_SPLIT_OK", "waiter_tid=10007", "waiter_tid=10006")(x),
                    sub("REPLY_CAP_RANK_SEAM_BEGIN", "waiter_tid=10007", "waiter_tid=10006")(x)]),
        ("an endpoint both backends receive on", lambda x: x.append(
            "D2_RECV_WAITER_PUBLISH endpoint=24 tid=10006 asid=7 recv_cap=4295032832")),
        ("an endpoint VFS's dispatcher also receives on", lambda x: x.append(
            "D2_RECV_WAITER_PUBLISH endpoint=24 tid=10002 asid=6 recv_cap=4295032832")),
        ("a duplicate delivery of one record", lambda x: x.extend(lane_dl[:2])),
        ("two deliveries sharing one record", lambda x: x.extend([lane_dl[0], lane_dl[1], lane_dl[2], lane_dl[3]])),
        ("a lane delivery whose NR 6 did not finalize", sub(DISPATCH + "nr=6", "finalized=1", "finalized=0")),
        ("a lane delivery without its reply-cap execution", drop("REPLY_CAP_RANK_SEAM_BEGIN")),
        ("a lane delivery's reply executed twice", lambda x: x.extend(lane_dl[2:])),
        ("a lane delivery that did not succeed", sub("IPCCALL_DELIVER_SPLIT_OK", "result=ok", "result=fail")),
        ("a client delivering to ramfs B", sub("IPCCALL_DELIVER_SPLIT_OK", "tid=10020 ", "tid=10009 ")),
        ("VFS's dispatcher unknown", drop("msg=VFS_SRV_ENTRY")),
    ):
        expect(False, fd(lmut(fn)), why)

    # VFS-RING1 recovery (twenty-first commit): lane 1, started by lane 0 (10020) while it commits
    # the /ram mount, forwarding to ramfs A on its own endpoint.
    l1_id = ["SPAWN_THREAD_SPLIT_OK parent_tid=10020 tid=10021 entry=0x40ee08 stack=0x47a020 tls=0x49a130 result=ok",
             "USER_LOG tid=10020 msg=VFS_MOUNT_LANE prefix=/ram instance=3 lane=1",
             "USER_LOG tid=10020 msg=VFS_LANE_START lane=1 tid=10021 reply_ep=4295032839 instance=3"]
    l1_dl = [x.replace("tid=10020 endpoint", "tid=10021 endpoint") for x in to_a]
    l1 = good + lane_id + l1_id + l1_dl
    expect(True, fd(l1), "lane 1, started by lane 0 on a mount commit, delivering to ramfs A")
    expect(True, fd(good + lane_id + l1_id + lane_dl + [x.replace("record_index=2 record_generation=154",
                                                                  "record_index=3 record_generation=160")
                                                        .replace("reply_index=2 reply_gen=154",
                                                                 "reply_index=3 reply_gen=160") for x in l1_dl]),
           "lane 0's delivery to ramfs B and lane 1's to ramfs A in one boot")
    sp1, ml1, st1_ = l1_id

    def l1mut(fn):
        x = list(l1)
        fn(x)
        return x
    for why, fn in (
        ("lane 1 without its mount commit record", lambda x: x.remove(ml1)),
        ("lane 1's mount commit logged twice", lambda x: x.insert(x.index(ml1), ml1)),
        ("a mount commit record naming another lane", lambda x: x.__setitem__(x.index(ml1), ml1.replace("lane=1", "lane=2"))),
        ("lane 1 created by the dispatcher, started by lane 0",
         lambda x: x.__setitem__(x.index(sp1), sp1.replace("parent_tid=10020", "parent_tid=10002"))),
        ("lane 1 created by lane 0, started by the dispatcher",
         lambda x: x.__setitem__(x.index(st1_), st1_.replace("USER_LOG tid=10020 ", "USER_LOG tid=10002 "))),
        ("lane 1 started by itself", lambda x: x.__setitem__(x.index(st1_), st1_.replace("USER_LOG tid=10020 ",
                                                                                          "USER_LOG tid=10021 "))),
        ("a second lane 0 started by lane 0", lambda x: x.__setitem__(x.index(st1_), st1_.replace("lane=1", "lane=0"))),
        ("a malformed lane number", lambda x: [x.__setitem__(x.index(st1_), st1_.replace("lane=1", "lane=01")),
                                               x.__setitem__(x.index(ml1), ml1.replace("lane=1", "lane=01"))]),
        ("a lane chained from lane 1", lambda x: [
            x.__setitem__(x.index(sp1), sp1.replace("parent_tid=10020", "parent_tid=10030")),
            x.__setitem__(x.index(st1_), st1_.replace("USER_LOG tid=10020 ", "USER_LOG tid=10030 "))]),
        ("two threads started as lane 1", lambda x: x.extend([
            sp1.replace("tid=10021", "tid=10022"), st1_.replace("tid=10021", "tid=10022")])),
        ("two lanes 0 started by the dispatcher", lambda x: x.extend([
            lane_id[4].replace("tid=10020", "tid=10023"), lane_id[5].replace("tid=10020", "tid=10023")])),
        ("lane 1's creation failed", lambda x: x.__setitem__(x.index(sp1), sp1.replace("result=ok", "result=fail"))),
        ("lane 1 delivering to VFS's dispatcher", sub("IPCCALL_DELIVER_SPLIT_OK", "endpoint=21 waiter_tid=10006",
                                                      "endpoint=10 waiter_tid=10002")),
    ):
        expect(False, fd(l1mut(fn)), why)

    g = mount_grader()
    syn = g.synthetic()
    expect(True, mount(syn), "the mount witness's registration evidence")
    expect(True, mount(g.synthetic(wide_ids=False)), "narrow")
    pub = [y for y in syn if "VFS_MOUNT_PUBLISHED" in y][0]
    for why, lines in (
        ("no /ram publication", [y for y in syn if "VFS_MOUNT_PUBLISHED" not in y]),
        ("doubled publication", syn + [pub]),
        ("the sender's number published", g.synthetic(nc="sender_slot")),
        ("a forward on another cap", [y.replace("send_cap=", "send_cap=9") if "VFS_FORWARD_CALL" in y else y for y in syn]),
        ("a short read", [y for y in syn if "VC1B_DATA k=1" not in y]),
        ("the wrong bytes", [y.replace("hex=0b", "hex=0c") if "VC1B_DATA k=0 off=0 " in y else y for y in syn]),
        ("the witness did not finish", [y for y in syn if "VC1B_END" not in y]),
        ("the ordinary registration in a mount image", syn + ["USER_LOG tid=1 msg=VFS_MOUNT_REGISTER_RAMFS_OK prefix=/ram"]),
        ("an fd-witness boot graded as a mount boot", good),
    ):
        expect(False, mount(lines), why)
    # The two workloads are exclusive: neither boot satisfies the other's obligations.
    expect(False, fd(syn), "a mount-witness boot graded as an fd boot")

    lg = _life_synthetic()
    expect(True, life(lg), "the lifetime witness's own obligations")

    def lmut(fn):
        x = list(lg)
        fn(x)
        return x
    for why, fn in (
        ("a launch that did not spawn", drop("spawned_tid=10012")),
        ("an extra spawn", lambda x: x.append("SPAWN_FROM_MO_OK image_id=11 spawned_tid=10020")),
        ("a second NR 29 refusal", lambda x: x.append(f"{DISPATCH}nr=29 cpu=0 result=handled_err code=2")),
        ("the refusal is another error", sub(DISPATCH + "nr=29 cpu=0 result=handled_err", "code=2", "code=9")),
        ("the refusal is not image 14's use", sub("VL1_GRANT_USE", "image_id=14", "image_id=11")),
        ("no fork", drop(DISPATCH + "nr=12")),
        ("child exit of another task", sub("msg=VL1_CHILD_EXIT", "tid=10016", "tid=10017")),
        ("driver failed", sub("VL1_WITNESS_DONE", "driver_ok=1", "driver_ok=0")),
        ("not a lifetime boot", lambda x: x.__delitem__(slice(0, len(x)))),
    ):
        expect(False, life(lmut(fn)), why)
    expect(False, life(good), "an fd-witness boot graded as a lifetime boot")
    expect(False, fd(lg), "a lifetime boot graded as an fd boot")

    sg = _st1_synthetic()
    expect(True, st1(sg), "the storage transport witness's own obligations")

    def smut(fn):
        x = list(sg)
        fn(x)
        return x
    for why, fn in (
        ("a replacement that did not spawn", drop("spawned_tid=10009")),
        ("an extra spawn", lambda x: x.append("SPAWN_FROM_MO_OK image_id=11 spawned_tid=10020")),
        ("a replacement of the wrong image", sub("spawned_tid=10008", "image_id=9", "image_id=11")),
        ("a refused NR 29", sub(DISPATCH + "nr=29 cpu=1", "result=ok", "result=handled_err code=2")),
        ("no fork", drop(DISPATCH + "nr=12")),
        ("the exit of another task", sub(DISPATCH + "nr=16", "outgoing=10010", "outgoing=10005")),
        ("child exit logged by another task", sub("msg=ST1_CHILD_EXIT", "tid=10010", "tid=10011")),
        ("witness failed", sub("ST1_WITNESS_DONE", "ok=1", "ok=0")),
        ("a park by another task", sub("IPCCALL_PARK_SPLIT_PUBLISHED", "tid=10004", "tid=10006")),
        ("a second NR 6", lambda x: x.append(f"{DISPATCH}nr=6 cpu=1 result=post_work_committed finalized=0")),
        ("NR 6 with another disposition", sub(DISPATCH + "nr=6", "result=post_work_committed finalized=0", "result=ok")),
        ("a delivery line without its route record", lambda x: x.append(
            f"{DISPATCH}nr=6 cpu=1 result=post_work_committed finalized=1")),
        ("a park outside the queue step", lambda x: x.append(
            "IPCCALL_PARK_SPLIT_PUBLISHED tid=10004 endpoint=18 endpoint_generation=1 reply_cap=9 record_index=5 "
            "record_generation=1 result=blocking_publication_pending")),
        ("no reap", drop(DISPATCH + "nr=31")),
        ("a reap of another task", sub("PM_ST1_REAP_EXITED_CHILD", "tid=10010", "tid=10011")),
        ("a failed reap", sub("PM_ST1_REAP_EXITED_CHILD", "status=0", "status=3")),
        ("not a storage boot", lambda x: x.__delitem__(slice(0, len(x)))),
    ):
        expect(False, st1(smut(fn)), why)
    dl = list(sg) + ["IPCCALL_DELIVER_SPLIT_OK tid=10010 endpoint=15 waiter_tid=10004 reply_cap=65563 record_index=1 "
                     "record_generation=339 len=50 result=ok",
                     f"{DISPATCH}nr=6 cpu=1 result=post_work_committed finalized=1",
                     "REPLY_CAP_RANK_SEAM_BEGIN waiter_tid=10004 reply_index=1 reply_gen=339",
                     "DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap result=ok"]
    expect(True, st1(dl), "a call delivered to a waiter on another CPU, with its route record")
    expect(False, st1(lg), "a lifetime boot graded as a storage boot")
    expect(False, life(sg), "a storage boot graded as a lifetime boot")
    pg = _perf_synthetic()
    expect(True, perf(pg), "the benchmark's own obligations")
    psub = lambda pat, a, b: (lambda x: [x.__setitem__(i, y.replace(a, b)) for i, y in enumerate(x) if pat in y])
    pdrop = lambda pat: (lambda x: [x.remove(y) for y in [y for y in x if pat in y]])

    def pmut(fn):
        x = list(pg)
        fn(x)
        return x
    for why, fn in (
        ("a client that was not spawned", pdrop("spawned_tid=10010")),
        ("a client spawned from another image", psub("spawned_tid=10011", "image_id=11", "image_id=8")),
        ("mount B not mounted", psub("VP1_MOUNT_B", "status=0", "status=2")),
        ("the benchmark failed", psub("VP1_SEAL", "result=ok", "result=fail")),
        ("an extra spawn", lambda x: x.append(f"{DISPATCH}nr=29 cpu=0 result=ok")),
        ("a delivery line without its route record", pdrop("IPCCALL_DELIVER_SPLIT_OK")),
        ("a parked call", lambda x: x.append(
            "IPCCALL_PARK_SPLIT_PUBLISHED tid=10009 endpoint=4 endpoint_generation=1 reply_cap=9 record_index=4 "
            "record_generation=1 result=blocking_publication_pending")),
        ("a fork", lambda x: x.append(f"{DISPATCH}nr=12 cpu=0 result=ok")),
        ("not a benchmark boot", lambda x: x.__delitem__(slice(0, len(x)))),
    ):
        expect(False, perf(pmut(fn)), why)
    # VFS-SESSION1: three exited clients named by init, one park by a VFS lane per full-queue rep.
    D = DISPATCH
    vs = list(pg[:-1]) + ["SPAWN_THREAD_SPLIT_OK parent_tid=10002 tid=10020 entry=0x1 stack=0x2 tls=0x3 result=ok",
                          "USER_LOG tid=10002 msg=VFS_LANE_START lane=0 tid=10020 reply_ep=7 instance=0"]
    for rep in range(3):
        vs += [f"USER_LOG tid=1 msg=VS1_FULL_D rep={rep} part=1 flood_accepted=8 full=1 vfs_in_send=1",
               f"IPCCALL_PARK_SPLIT_PUBLISHED tid=10020 endpoint=21 endpoint_generation=1 reply_cap=9 "
               f"record_generation={rep} result=blocking_publication_pending",
               f"{D}nr=6 cpu=0 result=post_work_committed finalized=0"]
    for t in (10030, 10031, 10032):
        vs += [f"SPAWN_FROM_MO_OK image_id=11 spawned_tid={t}", f"{D}nr=29 cpu=0 result=ok"] + _exit_records(t, 0) + [
               f"{D}nr=16 cpu=0 result=queue_advance_committed outgoing={t} captured=0 committed=0 a0=0"]
    vs += ["USER_LOG tid=1 msg=VS1_ABANDON round=exit mode=exit x_tid=10030 y_tid=10031 x_sent=1 y_sent=1",
           "USER_LOG tid=1 msg=VS1_D_EXIT x_tid=10032 open=0 reg=0 exit=0", pg[-1]]
    expect(True, perf(vs), "VFS-SESSION1's exited clients and full-queue parks, each named")

    def vmut(fn):
        x = list(vs)
        fn(x)
        return x
    for why, fn in (
        ("a park by a thread that is not VFS's", psub("IPCCALL_PARK_SPLIT_PUBLISHED tid=10020 endpoint=21 "
                                                       "endpoint_generation=1 reply_cap=9 record_generation=0",
                                                       "tid=10020", "tid=10012")),
        ("a park more than the full-queue repetitions", lambda x: x.extend([
            "IPCCALL_PARK_SPLIT_PUBLISHED tid=10020 endpoint=21 endpoint_generation=1 reply_cap=9 "
            "record_generation=7 result=blocking_publication_pending",
            f"{D}nr=6 cpu=0 result=post_work_committed finalized=0"])),
        ("an exited client that did not exit", pdrop("outgoing=10031")),
        ("an exit by a process init did not name", lambda x: x.append(
            f"{D}nr=16 cpu=0 result=queue_advance_committed outgoing=10009 captured=0 committed=0 a0=0")),
        ("an exited client spawned from another image",
         psub("spawned_tid=10032", "image_id=11", "image_id=9")),
        ("an exited client init never named", pdrop("VS1_D_EXIT")),
    ):
        expect(False, perf(vmut(fn)), why)
    # VFS-RING1: a ring-witness boot — one owner-exit client and one fork by client 10011.
    rg = list(pg[:-1])
    rg += ["SPAWN_FROM_MO_OK image_id=11 spawned_tid=10033", f"{D}nr=29 cpu=0 result=ok",
           "FORK_TXN_COMMITTED parent_tid=10011 child_tid=10040 parent_asid=5 child_asid=13 cpu=1 "
           "inherited_caps=12 wp_runs=9",
           f"{D}nr=12 cpu=1 result=ok", "RISCV_SPLIT_FINALIZE_OK nr=12 result=ok",
           "USER_LOG tid=10011 msg=VR1_FORK_PARENT child=10040 err=0 head0=0"] + _exit_records(10040, 0) + [
           f"{D}nr=16 cpu=0 result=queue_advance_committed outgoing=10040 captured=0 committed=0 a0=0"] + \
        _exit_records(10033, 1) + [
           f"{D}nr=16 cpu=1 result=queue_advance_committed outgoing=10033 captured=0 committed=0 a0=0",
           "USER_LOG tid=1 msg=VR1_EXIT x_tid=10033 setup=0 fill=0 unaccepted=4 exit=0", pg[-1]]
    expect(True, perf(rg), "VFS-RING1's exited client and its one client fork, each named")

    def rmut(fn):
        x = list(rg)
        fn(x)
        return x
    for why, fn in (
        ("a ring fork with no NR 12", lambda x: x.remove(f"{D}nr=12 cpu=1 result=ok")),
        ("a ring fork by a task init never named", lambda x: x.__setitem__(
            x.index("USER_LOG tid=10011 msg=VR1_FORK_PARENT child=10040 err=0 head0=0"),
            "USER_LOG tid=10099 msg=VR1_FORK_PARENT child=10040 err=0 head0=0")),
        ("a fork child that never exited", lambda x: x.remove(
            f"{D}nr=16 cpu=0 result=queue_advance_committed outgoing=10040 captured=0 committed=0 a0=0")),
        ("a ring exit client init never named", lambda x: x.remove(
            "USER_LOG tid=1 msg=VR1_EXIT x_tid=10033 setup=0 fill=0 unaccepted=4 exit=0")),
    ):
        expect(False, perf(rmut(fn)), why)
    expect(False, perf(sg), "a storage boot graded as a benchmark boot")
    expect(False, st1(pg), "a benchmark boot graded as a storage boot")

    # VFS-RING1 recovery: the claimed-receiver witness's settle thread T (a client's thread) and
    # its one exit, owed only by the settle witness image, tied to init's VR1_SETTLE_PAIR_SECOND.
    T = "10077"
    settle_lines = [
        f"USER_LOG tid=1 msg=VR1_SETTLE_PAIR_SECOND parent=10011 thread={T} spawned=1 role=1 requests=64 "
        "ok=64 bad=0 errs=0 answered=1",
        f"EXIT_TASK_CLAIM_RETIRED tid={T} asid=14 pid=10011 code=0 token=1 caller_records=0",
        f"EXIT_TASK_SYSCALL_DISPATCHED nr=16 tid={T} asid=14 target=self result=ok",
        f"EXIT_TASK_LIFECYCLE_TRANSITION tid={T} asid=14 syscall_returns=0 result=ok",
        f"QUEUE_ADVANCING_DISPATCH_DEFERRED reason=exit_current_task_switch_required tid={T} cpu=1",
        f"{D}nr=16 cpu=1 result=queue_advance_committed outgoing={T} captured=0 committed=0 a0=0",
    ]
    se = list(rg[:-1]) + settle_lines + [rg[-1]]
    expect(True, perf(se, settle=True), "the settle thread's one exit on the settle witness image")
    f, facts, _ = perf(se, settle=True)
    assert facts.get("settle_thread") == T, facts
    expect(False, perf(se), "the same extra exit on an ordinary benchmark image")
    expect(False, perf(rg, settle=True), "a settle witness image without its settle thread")

    def smut(fn):
        x = list(se)
        fn(x)
        return x
    exit_line = settle_lines[-1]
    for why, fn in (
        ("a missing settle exit", lambda x: x.remove(exit_line)),
        ("a duplicate settle exit", lambda x: x.insert(x.index(exit_line), exit_line)),
        ("the right total with the wrong TID", lambda x: x.__setitem__(
            x.index(exit_line), exit_line.replace(f"outgoing={T}", "outgoing=10099"))),
        ("a settle exit with another disposition", lambda x: x.__setitem__(
            x.index(exit_line), exit_line.replace("captured=0", "captured=1"))),
        ("a nonzero exit code", lambda x: x.__setitem__(
            x.index(settle_lines[1]), settle_lines[1].replace("code=0", "code=1"))),
        ("no exit claim", lambda x: x.remove(settle_lines[1])),
        ("no lifecycle transition", lambda x: x.remove(settle_lines[3])),
        ("the exit switch deferred on another CPU", lambda x: x.__setitem__(
            x.index(settle_lines[4]), settle_lines[4].replace("cpu=1", "cpu=0"))),
        ("no settle record", lambda x: x.remove(settle_lines[0])),
        ("two settle records", lambda x: x.insert(0, settle_lines[0])),
        ("an unspawned settle thread", lambda x: x.__setitem__(
            x.index(settle_lines[0]), settle_lines[0].replace("spawned=1", "spawned=0"))),
        ("a settle record by another task", lambda x: x.__setitem__(
            x.index(settle_lines[0]), settle_lines[0].replace("USER_LOG tid=1 ", "USER_LOG tid=10011 "))),
        ("a settle thread that is one of init's clients", lambda x: x.__setitem__(
            x.index(settle_lines[0]), settle_lines[0].replace(f"thread={T}", "thread=10011"))),
    ):
        expect(False, perf(smut(fn), settle=True), why)
    # The binding decides, and only a verified one whose two images agree.
    b = "ARTIFACT_BINDING arch=riscv64 kernel_features={k} initramfs_features={i} result=ok"
    assert settle_witness(b.format(k="nr6-settle-witness,vfs-perf-witness",
                                   i="nr6-settle-witness,vfs-perf-witness")) == (True, [])
    assert settle_witness(b.format(k="vfs-perf-witness", i="vfs-perf-witness")) == (False, [])
    assert settle_witness(b.format(k="nr6-settle-witness,vfs-perf-witness", i="vfs-perf-witness"))[0] is None
    assert settle_witness(b.format(k="x", i="x").replace("result=ok", "result=fail"))[0] is None
    assert settle_witness("")[0] is None
    n += 5

    # VFS-RING1 recovery (nineteenth commit): the refusal control. Its injected refusal of the
    # settle thread's own call (found=receiver_not_claimable, on VFS's dispatcher endpoint) and a
    # client's, and the failed seal that is their consequence.
    vfs_lines = ["D2_RECV_WAITER_PUBLISH endpoint=4 tid=10002 asid=3 recv_cap=4295032836"]
    ord_t = (f"IPCCALL_QUEUED_SPLIT_ORDERING tid={T} endpoint=4 reason=waiter_appeared "
             "found=receiver_not_claimable result=would_block")
    ref_t = (f"IPCCALL_QUEUED_SPLIT_REFUSED reason=waiter_ordering tid={T} endpoint=4 endpoint_generation=1 "
             "err=WouldBlock result=ok")
    ord_c = ord_t.replace(f"tid={T}", "tid=10010")
    ref_c = ref_t.replace(f"tid={T}", "tid=10010")
    fail_seal = rg[-1].replace("result=ok fails=0", "result=fail fails=3")
    rf = vfs_lines + list(se[:-1]) + [ord_t, "NR6_SETTLE_PROBE phase=release_detail", ref_t, ord_c, ref_c,
                                      fail_seal]
    expect(True, perf(rf, settle=True, refuse=True), "the refusal control's injected refusal and its failed seal")
    f, facts, _ = perf(rf, settle=True, refuse=True)
    assert (facts.get("refused"), facts.get("refused_disputed")) == (2, 1), facts
    expect(True, perf(rf[:-1] + [rg[-1]], settle=True, refuse=True),
           "the refusal control with its refusals and a seal of result=ok")

    def fmut(fn):
        x = list(rf)
        fn(x)
        return x
    rep = lambda old, new: (lambda x: x.__setitem__(x.index(old), new))
    for why, fn in (
        ("a failed seal without any injected refusal", lambda x: [x.remove(y) for y in (ord_t, ref_t, ord_c, ref_c)]),
        ("a failed seal whose only refusal is another client's (a missed interleaving)",
         lambda x: [x.remove(y) for y in (ord_t, ref_t)]),
        ("the settle thread refused at another state", rep(ord_t, ord_t.replace("receiver_not_claimable",
                                                                                "receiver_blocked"))),
        ("the settle thread refused on an endpoint VFS's dispatcher does not receive on",
         lambda x: [rep(ord_t, ord_t.replace("endpoint=4", "endpoint=9"))(x),
                    rep(ref_t, ref_t.replace("endpoint=4 ", "endpoint=9 "))(x)]),
        ("a refusal without its ordering record", lambda x: x.remove(ord_c)),
        ("an ordering record without its refusal", lambda x: x.remove(ref_c)),
        ("a refusal printed before its ordering record",
         lambda x: [x.remove(ref_c), x.insert(x.index(ord_c), ref_c)]),
        ("a refusal on another endpoint than its ordering", rep(ref_c, ref_c.replace("endpoint=4 ", "endpoint=5 "))),
        ("a refusal that is not WouldBlock", rep(ref_c, ref_c.replace("err=WouldBlock", "err=WrongObject"))),
        ("a refusal by a task outside the benchmark",
         lambda x: x.__setitem__(slice(-1, -1), [ord_c.replace("tid=10010", "tid=10099"),
                                                 ref_c.replace("tid=10010", "tid=10099")])),
        ("a seal of result=fail with fails=0", rep(fail_seal, fail_seal.replace("fails=3", "fails=0"))),
        ("a seal of result=ok with fails=3", rep(fail_seal, fail_seal.replace("result=fail", "result=ok"))),
        ("a malformed seal (no b_tid)", rep(fail_seal, fail_seal.replace(" b_tid=10008", ""))),
        ("a malformed seal (an extra token)", rep(fail_seal, fail_seal + " late")),
        ("a seal naming another mount B", rep(fail_seal, fail_seal.replace("b_tid=10008", "b_tid=10009"))),
        ("a seal by another task", rep(fail_seal, fail_seal.replace("USER_LOG tid=1 ", "USER_LOG tid=10009 "))),
        ("two seals", lambda x: x.append(fail_seal)),
        ("the settle thread's exit missing on the control", lambda x: x.remove(exit_line)),
    ):
        expect(False, perf(fmut(fn), settle=True, refuse=True), why)
    expect(False, perf(rf, settle=True), "the same refusals and failed seal on the ordinary settle witness image")
    expect(False, perf(rf[:-1] + [rg[-1]], settle=True), "the same refusals on the settle witness image, seal ok")
    expect(False, perf(vfs_lines + list(pg[:-1]) + [ord_c, ref_c, pg[-1]]),
           "a waiter_ordering refusal on an ordinary benchmark image")
    rb = "ARTIFACT_BINDING arch=riscv64 kernel_features={k} initramfs_features={i} result=ok"
    ctl = "nc-nr6-waiter-refuse,nr6-settle-witness,vfs-perf-witness"
    assert refuse_control(rb.format(k=ctl, i=ctl)) == (True, [])
    assert refuse_control(rb.format(k="nr6-settle-witness,vfs-perf-witness",
                                    i="nr6-settle-witness,vfs-perf-witness")) == (False, [])
    assert refuse_control(rb.format(k=ctl, i="nr6-settle-witness,vfs-perf-witness"))[0] is None
    assert refuse_control(rb.format(k="nc-nr6-waiter-refuse,vfs-perf-witness",
                                    i="nc-nr6-waiter-refuse,vfs-perf-witness"))[0] is None
    assert refuse_control(rb.format(k=ctl + ",console-quiet", i=ctl + ",console-quiet"))[0] is None
    assert refuse_control(rb.format(k=ctl + ",nc-nr6-settle-unrelated", i=ctl + ",nc-nr6-settle-unrelated"))[0] is None
    assert refuse_control(rb.format(k=ctl, i=ctl).replace("result=ok", "result=fail"))[0] is None
    assert refuse_control("")[0] is None
    n += 8
    n += _adversarial(pg, vs, sg, rf, se, T)
    print(f"RISCV_WORKLOAD_OBLIGATIONS_SELF_TEST result=ok cases={n}")


def main(argv):
    if argv[:1] == ["--self-test"]:
        self_test()
        return 0
    if argv[:1] == ["profile"] and len(argv) == 3 and argv[1] == "--binding":
        p, f = profile(argv[2])
        for x in f:
            print(f"[fail] RISC-V workload: {x}")
        if p is None:
            return 1
        print(f"RISCV_WORKLOAD profile={p}")
        return 0
    if argv[:1] == ["census"] and len(argv) == 6 and argv[2] == "--workload" and argv[4] == "--binding":
        return census(argv[1], argv[3], argv[5])
    if argv[:1] == ["fd"] and len(argv) == 2:
        return report(FD, *fd(argv[1])[:2])
    if argv[:1] == ["mount"] and len(argv) == 2:
        return report(MOUNT, *mount(load(argv[1])))
    if argv[:1] == ["life"] and len(argv) == 2:
        return report(LIFE, *life(argv[1])[:2])
    if argv[:1] == ["st1"] and len(argv) == 2:
        return report(ST1, *st1(argv[1])[:2])
    if argv[:1] == ["vs2"] and len(argv) == 2:
        return report(VS2, *vs2(argv[1])[:2])
    if argv[:1] == ["vc3"] and len(argv) == 2:
        return report(VC3, *vc3(argv[1])[:2])
    if argv[:1] == ["perf"] and len(argv) == 4 and argv[2] == "--binding":
        settle, f = settle_witness(argv[3])
        refuse, g = refuse_control(argv[3])
        if settle is None or refuse is None:
            return report(PERF, f + g, {})
        return report(PERF, *perf(argv[1], settle, refuse)[:2])
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
