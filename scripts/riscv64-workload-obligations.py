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

The workload is never chosen by a caller. It is derived from the boot's verified ARTIFACT_BINDING
line (scripts/artifact-provenance.py `verify`): the features the bound kernel and initramfs were
built with. Any other image, the terminal-fault cell included, is graded exactly as before.

Subcommands (each prints `[fail] …` lines and exits 1 on any failure, 0 otherwise):
  profile  --binding LINE   print `RISCV_WORKLOAD profile=<core|vfs-fd-witness|vfs-mount-witness|...>`
                            (refuses a failed binding, or a kernel and initramfs that disagree, or
                            both witness workloads in one image).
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
  perf LOG --binding LINE   the VFS benchmark's extra obligations: exactly nine SPAWN_FROM_MO_OK and
                            nine NR 29 `result=ok` (the core five, mount B named by init's VP1_MOUNT_B
                            tid status=0 and the three clients named by its VP1_CLIENT tid, each one
                            image-11 spawn), plus one per exited client init names (VS1_ABANDON
                            round=exit, VS1_D_EXIT); init's VP1_SEAL result=ok; NR 6 dispatches on
                            the deliver route, one `finalized=1` per IPCCALL_DELIVER_SPLIT_OK, and
                            exactly one parked call (`finalized=0`) by a VFS thread per full-queue
                            repetition; no NR 12; exactly one NR 16 per exited client, by it.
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
  --self-test               the rules on synthetic boots.
"""
import importlib.util
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
FD, MOUNT, LIFE = "vfs-fd-witness", "vfs-mount-witness", "vfs-lifetime-witness"
ST1 = "storage-transport-witness"
PERF = "vfs-perf-witness"
SETTLE = "nr6-settle-witness"  # VFS-RING1 recovery: the claimed-receiver witness (a perf image)
REFUSE = "nc-nr6-waiter-refuse"  # VFS-RING1 recovery: its refusal control (the pre-repair policy)
REFUSE_IMAGE = frozenset((PERF, SETTLE, REFUSE))
WORKLOADS = (FD, MOUNT, LIFE, ST1, PERF)
PERF_SPAWNS = 4                # VFS-PERF1: mount B and three clients, all image 11
CORE_IMAGE_SPAWNS = 5          # the ordinary census: images 7, 8, 9, 11, 12
MOUNT_RULES = ("CORE", "IDENTITY", "BYTES")
DISPATCH = "YARM_LOCK_SPLIT_DISPATCH arch=riscv64 "


def kv(text):
    return dict(re.findall(r"(\w+)=(\S+)", text))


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
    with open(path, "r", errors="replace") as fh:
        text = fh.read()
    # Count complete records only (a boot ended by its timeout can cut the last one).
    lines = text.replace("\r", "\n").split("\n")
    if text and not text.endswith(("\n", "\r")):
        lines = lines[:-1]
    return [x for x in lines if x]


def user(lines, tag):
    """[(tid, fields)] for `USER_LOG tid=T msg=TAG …` lines."""
    out = []
    for x in lines:
        m = re.search(r"USER_LOG tid=(\d+) msg=" + tag + r"(?: (.*))?$", x)
        if m:
            out.append((m.group(1), kv(m.group(2) or "")))
    return out


def kernel(lines, prefix):
    return [kv(x[x.index(prefix):]) for x in lines if prefix in x and "USER_LOG" not in x]


def one(seq, what, fails):
    if len(seq) != 1:
        fails.append(f"{what}: {len(seq)} records, expected exactly 1")
        return None
    return seq[0]


def fd(lines):
    fails, facts = [], {}
    begin = one(user(lines, "VC1C_BEGIN"), "VC1C_BEGIN", fails)
    second = one(user(lines, "VC1C_SECOND_RAMFS"), "VC1C_SECOND_RAMFS", fails)
    seal = one(user(lines, "VC1C_FD_WITNESS_SEAL"), "VC1C_FD_WITNESS_SEAL", fails)
    thread = one(user(lines, "VC1C_THREAD"), "VC1C_THREAD", fails)
    tex = one(user(lines, "VC1C_THREAD_EXIT"), "VC1C_THREAD_EXIT", fails)
    parent = one(user(lines, "VC1C_FORK_PARENT"), "VC1C_FORK_PARENT", fails)
    cex = one(user(lines, "VC1C_CHILD_EXIT"), "VC1C_CHILD_EXIT", fails)
    if None in (begin, second, seal, thread, tex, parent, cex):
        return [f"WITNESS: {x}" for x in fails], facts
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

    # SPAWN
    oks = kernel(lines, "SPAWN_FROM_MO_OK ")
    ram = sorted(o.get("spawned_tid") for o in oks if o.get("image_id") == "11")
    if len(oks) != CORE_IMAGE_SPAWNS + 1:
        fails.append(f"SPAWN: {len(oks)} successful NR 29 spawns, expected {CORE_IMAGE_SPAWNS + 1} "
                     f"(the core image's {CORE_IMAGE_SPAWNS} and the second ramfs)")
    if ram != sorted([tid_a, tid_b]):
        fails.append(f"SPAWN: image-11 spawns {ram} are not the ordinary ramfs {tid_a} and the second ramfs {tid_b}")
    init_ram = [f.get("child_tid") for _, f in user(lines, "INIT_RAMFS_SPAWN_OK")]
    if init_ram != [tid_a]:
        fails.append(f"SPAWN: INIT_RAMFS_SPAWN_OK {init_ram} is not the ordinary ramfs {tid_a}")

    # FORK
    d12 = [x for x in lines if x.startswith(DISPATCH + "nr=12 ")]
    if len(d12) != 1 or not re.fullmatch(DISPATCH + r"nr=12 cpu=\d+ result=ok", d12[0].strip() if d12 else ""):
        fails.append(f"FORK: NR 12 dispatches {d12}, expected exactly one `result=ok`")
    fin = [x for x in lines if x.strip() == "RISCV_SPLIT_FINALIZE_OK nr=12 result=ok"]
    if len(fin) != 1:
        fails.append(f"FORK: {len(fin)} NR 12 finalizations, expected 1")
    txn = kernel(lines, "FORK_TXN_COMMITTED ")
    if [(x.get("parent_tid"), x.get("child_tid")) for x in txn] != [(init, c)]:
        fails.append(f"FORK: committed forks {[(x.get('parent_tid'), x.get('child_tid')) for x in txn]}, "
                     f"expected exactly init {init} forking the witness child {c}")

    # EXIT
    d16 = [x for x in lines if x.startswith(DISPATCH + "nr=16 ")]
    outs = []
    for x in d16:
        m = re.fullmatch(DISPATCH + r"nr=16 cpu=(\d+) result=queue_advance_committed outgoing=(\d+) "
                         r"captured=0 committed=0 a0=\d+", x.strip())
        if not m:
            fails.append(f"EXIT: NR 16 dispatch with another disposition: {x.strip()}")
            continue
        outs.append((m.group(2), m.group(1)))
    if len(d16) != 2 or sorted(o for o, _ in outs) != sorted([t, c]):
        fails.append(f"EXIT: NR 16 dispatches for {[o for o, _ in outs]} ({len(d16)} lines), expected "
                     f"exactly the thread {t} and the fork child {c}")
    for tid, cpu in outs:
        if tid not in (t, c):
            continue
        sd = [x for x in kernel(lines, "EXIT_TASK_SYSCALL_DISPATCHED ") if x.get("tid") == tid]
        lt = [x for x in kernel(lines, "EXIT_TASK_LIFECYCLE_TRANSITION ") if x.get("tid") == tid]
        cr = [x for x in kernel(lines, "EXIT_TASK_CLAIM_RETIRED ") if x.get("tid") == tid]
        df = [x for x in kernel(lines, "QUEUE_ADVANCING_DISPATCH_DEFERRED ")
              if x.get("tid") == tid and x.get("reason") == "exit_current_task_switch_required"]
        if len(sd) != 1 or (sd[0].get("nr"), sd[0].get("result")) != ("16", "ok"):
            fails.append(f"EXIT: tid {tid}: {len(sd)} EXIT_TASK_SYSCALL_DISPATCHED nr=16 result=ok")
        if len(lt) != 1 or (lt[0].get("syscall_returns"), lt[0].get("result")) != ("0", "ok"):
            fails.append(f"EXIT: tid {tid}: lifecycle transition {lt}")
        if len(cr) != 1 or cr[0].get("code") != "0":
            fails.append(f"EXIT: tid {tid}: exit claim {cr}, expected one with code=0")
        if len(df) != 1 or df[0].get("cpu") != cpu:
            fails.append(f"EXIT: tid {tid}: the exit switch was deferred on {[x.get('cpu') for x in df]}, "
                         f"not once on the dispatch's CPU {cpu}")
    n6 = fd_deliveries(lines, {init, t, c}, fails, (tid_a, tid_b))
    facts.update(nr12=len(d12), nr16=len(d16), nr29_ok=len(oks), nr6=n6)
    return fails, facts


def vfs_lanes(lines, vfs_tid):
    """VFS-RING1 recovery (twentieth and twenty-first commits): {lane tid: index of its thread
    creation} for each VFS lane started on VFS's own production path
    (crates/yarm-control-plane-servers/src/control_plane/vfs/lanes.rs `spawn_lane`: the starter
    creates the thread, then logs `VFS_LANE_START lane=N tid=L ...` once the lane acknowledges).
    - Lane 0 is started by the dispatcher: exactly one `SPAWN_THREAD_SPLIT_OK parent_tid=<dispatcher>
      tid=L ... result=ok` and exactly one VFS_LANE_START lane=0 naming L, both the dispatcher's,
      and only one such lane.
    - Lane N >= 1 is started by lane 0 while it commits a mount (`start_lane_for`, from
      `commit_mount` on lane 0): exactly one SPAWN_THREAD_SPLIT_OK parent_tid=<lane 0> tid=L
      result=ok, exactly one VFS_LANE_START lane=N naming L and exactly one
      `VFS_MOUNT_LANE ... lane=N`, all three lane 0's, each N once.
    A thread with any other creation or start record is no lane."""
    spawns, starts = {}, {}
    for i, x in enumerate(lines):
        if x.startswith("SPAWN_THREAD_SPLIT_OK "):
            f = kv(x)
            spawns.setdefault(f.get("tid"), []).append((f.get("parent_tid"), f.get("result"), i))
    for t, f in user(lines, "VFS_LANE_START"):
        starts.setdefault(f.get("tid"), []).append((t, f.get("lane")))

    def started_by(tid, parent, lane_ok):
        sp, st = spawns.get(tid, []), starts.get(tid, [])
        if len(sp) != 1 or len(st) != 1 or sp[0][:2] != (parent, "ok") or st[0][0] != parent:
            return None
        return sp[0][2] if lane_ok(st[0][1]) and tid not in (vfs_tid, parent) else None
    zero = {t: i for t in spawns if (i := started_by(t, vfs_tid, lambda n: n == "0")) is not None}
    if len(zero) != 1:
        return {}
    lane0 = next(iter(zero))
    mounted = [f.get("lane") for t, f in user(lines, "VFS_MOUNT_LANE") if t == lane0]
    more = {}
    for t in spawns:
        i = started_by(t, lane0, lambda n: (n or "").isdigit() and n != "0" and not n.startswith("0")
                       and mounted.count(n) == 1)
        if i is not None:
            more.setdefault(starts[t][0][1], []).append((t, i))
    return {**zero, **{v[0][0]: v[0][1] for v in more.values() if len(v) == 1}}


def fd_deliveries(lines, callers, fails, backends=()):
    """VFS-RING1 recovery — the fd workload's NR 6 deliveries to VFS, each tied to its own call.

    An ordinary NR 6 by the fd witness (init, its second thread or its fork child) reaches VFS's
    dispatcher blocked in its receive on the other CPU whenever timing puts the caller there: the
    kernel delivers it through the split deliver route, which prints one `IPCCALL_DELIVER_SPLIT_OK`
    and one `nr=6 … result=post_work_committed finalized=1` dispatch. Zero or more of them are
    owed, and each counts only when it is exactly that: the dispatch pairs, in order, with one
    delivery record whose caller is one of `callers`, whose receiver is VFS's dispatcher
    (`VFS_SRV_ENTRY`'s tid) and whose endpoint is one that dispatcher receives on; that record's
    reply-cap executor ran exactly once for the delivery's own record incarnation
    (`REPLY_CAP_RANK_SEAM_BEGIN waiter_tid reply_index reply_gen`), and every reply-cap executor in
    the boot finished `result=ok`. Returns the count; any other NR 6 line fails.

    VFS-RING1 recovery (twentieth and twenty-first commits): VFS forwards a client's request on one
    of its lanes to the RAMFS backend that owns the path, and that call takes the same split deliver
    route when the
    backend is blocked in its receive on the other CPU (qual-4's W_fd: lane 0 to ramfs B). Such a
    delivery counts only when its caller is a VFS lane started on VFS's own path (`vfs_lanes`: lane
    0 by the dispatcher, a later lane by lane 0 during a mount commit, the creation before the
    delivery), its receiver is one of the fd workload's two RAMFS `backends`, and its endpoint is
    one that backend receives on and no other backend or VFS's dispatcher does (its own). It is then
    held to every rule above: finalized dispatch in order, a distinct record incarnation, and
    exactly one reply-cap execution for it. A client's delivery is still owed to VFS's dispatcher
    only."""
    d6 = [(i, x.strip()) for i, x in enumerate(lines) if x.startswith(DISPATCH + "nr=6 ")]
    delivers = [(i, kv(x)) for i, x in enumerate(lines) if x.startswith("IPCCALL_DELIVER_SPLIT_OK ")]
    if not d6 and not delivers:
        return 0
    vfs = [t for t, _ in user(lines, "VFS_SRV_ENTRY")]
    vfs_tid = vfs[0] if len(vfs) == 1 else None
    if vfs_tid is None:
        fails.append(f"DELIVER: {len(vfs)} VFS_SRV_ENTRY records, so VFS's dispatcher is not known")
        return len(d6)
    vfs_eps = {kv(x).get("endpoint") for x in lines
               if x.startswith("D2_RECV_WAITER_PUBLISH ") and kv(x).get("tid") == vfs_tid}
    lanes = vfs_lanes(lines, vfs_tid)
    eps_of = {b: {kv(x).get("endpoint") for x in lines
                  if x.startswith("D2_RECV_WAITER_PUBLISH ") and kv(x).get("tid") == b} for b in backends}
    seams = [(i, kv(x)) for i, x in enumerate(lines) if x.startswith("REPLY_CAP_RANK_SEAM_BEGIN ")]
    done_ok = sum(1 for x in lines if x.strip() == "DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap result=ok")
    failed = [x.strip() for x in lines if x.startswith("DISPATCH_POST_WORK_FAIL kind=blocked_waiter_reply_cap")]
    for _, x in d6:
        if not re.fullmatch(DISPATCH + r"nr=6 cpu=\d+ result=post_work_committed finalized=1", x):
            fails.append(f"DELIVER: an NR 6 dispatch that is not a finalized delivery: {x}")
    if len(d6) != len(delivers):
        fails.append(f"DELIVER: {len(d6)} NR 6 dispatches for {len(delivers)} IPCCALL_DELIVER_SPLIT_OK, "
                     f"expected exactly one per delivery")
    records = []
    for k, (di, d) in enumerate(delivers):
        who = f"delivery {k} ({d.get('tid')} -> {d.get('waiter_tid')} on {d.get('endpoint')})"
        if d.get("result") != "ok":
            fails.append(f"DELIVER: {who} is not result=ok")
        if d.get("tid") in lanes:
            # A VFS lane forwarding to a RAMFS backend, on that backend's own endpoint.
            w, ep = d.get("waiter_tid"), d.get("endpoint")
            if w not in eps_of:
                fails.append(f"DELIVER: {who}: the receiver is not one of the fd workload's RAMFS backends "
                             f"{sorted(eps_of)}")
            else:
                others = vfs_eps.union(*[e for b, e in eps_of.items() if b != w])
                if ep not in eps_of[w]:
                    fails.append(f"DELIVER: {who}: the endpoint is not one its RAMFS backend {w} receives on "
                                 f"{sorted(eps_of[w])}")
                elif ep in others:
                    fails.append(f"DELIVER: {who}: endpoint {ep} is also received on by another server, "
                                 f"so it is not the backend's own")
            if not lanes[d.get("tid")] < di:
                fails.append(f"DELIVER: {who}: the lane's thread creation does not precede its delivery")
        else:
            if d.get("tid") not in callers:
                fails.append(f"DELIVER: {who}: the caller is not the fd workload's {sorted(callers)}")
            if d.get("waiter_tid") != vfs_tid:
                fails.append(f"DELIVER: {who}: the receiver is not VFS's dispatcher {vfs_tid}")
            if d.get("endpoint") not in vfs_eps:
                fails.append(f"DELIVER: {who}: the endpoint is not one VFS's dispatcher receives on {sorted(vfs_eps)}")
        if k < len(d6) and not di < d6[k][0]:
            fails.append(f"DELIVER: {who} does not precede its NR 6 dispatch")
        rec = (d.get("waiter_tid"), d.get("record_index"), d.get("record_generation"))
        records.append(rec)
        ran = [s for si, s in seams if si > di
               and (s.get("waiter_tid"), s.get("reply_index"), s.get("reply_gen")) == rec]
        if len(ran) != 1:
            fails.append(f"DELIVER: {who}: {len(ran)} reply-cap executions for its record "
                         f"{rec[1]}/{rec[2]}, expected exactly 1")
    if len(set(records)) != len(records):
        fails.append(f"DELIVER: delivery records {records} are not distinct: one call matched twice")
    if failed or done_ok != len(seams):
        fails.append(f"DELIVER: {len(seams)} reply-cap executions, {done_ok} finished ok, failures {failed}")
    return len(d6)


def fork_exit(lines, init, c, fails):
    """The one fork child C of init: its NR 12 and its NR 16, each with their own records."""
    d12 = [x for x in lines if x.startswith(DISPATCH + "nr=12 ")]
    if len(d12) != 1 or not re.fullmatch(DISPATCH + r"nr=12 cpu=\d+ result=ok", d12[0].strip() if d12 else ""):
        fails.append(f"FORK: NR 12 dispatches {d12}, expected exactly one `result=ok`")
    fin = [x for x in lines if x.strip() == "RISCV_SPLIT_FINALIZE_OK nr=12 result=ok"]
    if len(fin) != 1:
        fails.append(f"FORK: {len(fin)} NR 12 finalizations, expected 1")
    txn = kernel(lines, "FORK_TXN_COMMITTED ")
    if [(x.get("parent_tid"), x.get("child_tid")) for x in txn] != [(init, c)]:
        fails.append(f"FORK: committed forks {[(x.get('parent_tid'), x.get('child_tid')) for x in txn]}, "
                     f"expected exactly init {init} forking the witness child {c}")
    d16 = [x for x in lines if x.startswith(DISPATCH + "nr=16 ")]
    outs = []
    for x in d16:
        m = re.fullmatch(DISPATCH + r"nr=16 cpu=(\d+) result=queue_advance_committed outgoing=(\d+) "
                         r"captured=0 committed=0 a0=\d+", x.strip())
        if not m:
            fails.append(f"EXIT: NR 16 dispatch with another disposition: {x.strip()}")
            continue
        outs.append((m.group(2), m.group(1)))
    if len(d16) != 1 or [o for o, _ in outs] != [c]:
        fails.append(f"EXIT: NR 16 dispatches for {[o for o, _ in outs]} ({len(d16)} lines), expected "
                     f"exactly the fork child {c}")
    for tid, cpu in outs:
        if tid == c:
            exit_records(lines, tid, cpu, fails)
    return len(d12), len(d16)


def exit_records(lines, tid, cpu, fails, rule="EXIT"):
    """The kernel's own records of task `tid`'s one NR 16, dispatched on `cpu`: exactly one
    EXIT_TASK_SYSCALL_DISPATCHED nr=16 result=ok, one lifecycle transition syscall_returns=0
    result=ok, one exit claim with code=0, and one exit switch deferred on the dispatch's CPU."""
    sd = [x for x in kernel(lines, "EXIT_TASK_SYSCALL_DISPATCHED ") if x.get("tid") == tid]
    lt = [x for x in kernel(lines, "EXIT_TASK_LIFECYCLE_TRANSITION ") if x.get("tid") == tid]
    cr = [x for x in kernel(lines, "EXIT_TASK_CLAIM_RETIRED ") if x.get("tid") == tid]
    df = [x for x in kernel(lines, "QUEUE_ADVANCING_DISPATCH_DEFERRED ")
          if x.get("tid") == tid and x.get("reason") == "exit_current_task_switch_required"]
    if len(sd) != 1 or (sd[0].get("nr"), sd[0].get("result")) != ("16", "ok"):
        fails.append(f"{rule}: tid {tid}: {len(sd)} EXIT_TASK_SYSCALL_DISPATCHED nr=16 result=ok")
    if len(lt) != 1 or (lt[0].get("syscall_returns"), lt[0].get("result")) != ("0", "ok"):
        fails.append(f"{rule}: tid {tid}: lifecycle transition {lt}")
    if len(cr) != 1 or cr[0].get("code") != "0":
        fails.append(f"{rule}: tid {tid}: exit claim {cr}, expected one with code=0")
    if len(df) != 1 or df[0].get("cpu") != cpu:
        fails.append(f"{rule}: tid {tid}: the exit switch was deferred on {[x.get('cpu') for x in df]}, "
                     f"not once on the dispatch's CPU {cpu}")


LIFE_LAUNCHES = 4          # success_1..3 and after: image 11 each
LIFE_FAILED = 5            # the failed handoffs: PM refuses image 14 once each
NR29_REFUSED = "2"         # InvalidArgs: the fixture is not an ELF


def life(lines):
    fails, facts = [], {}
    begin = one(user(lines, "VL1_BEGIN"), "VL1_BEGIN", fails)
    done = one(user(lines, "VL1_WITNESS_DONE"), "VL1_WITNESS_DONE", fails)
    wake = one(user(lines, "VL1_FORK_PARENT_WAKE"), "VL1_FORK_PARENT_WAKE", fails)
    cex = one(user(lines, "VL1_CHILD_EXIT"), "VL1_CHILD_EXIT", fails)
    if None in (begin, done, wake, cex):
        return [f"WITNESS: {x}" for x in fails], facts
    init, c = begin[0], wake[1].get("child")
    facts.update(init=init, fork_child=c)
    if done[0] != init or done[1].get("driver_ok") != "1":
        fails.append(f"WITNESS: VL1_WITNESS_DONE {done} is not init's driver_ok=1")
    if wake[0] != init or cex[0] != c:
        fails.append(f"WITNESS: the fork parent {wake[0]} / child exit {cex[0]} are not init {init} / child {c}")
    # SPAWN
    oks = kernel(lines, "SPAWN_FROM_MO_OK ")
    cycles = [f for t, f in user(lines, "VL1_CYCLE") if t == init and f.get("spawned") == "1"]
    launched = sorted(f.get("tid") for f in cycles)
    witness_ok = sorted(o.get("spawned_tid") for o in oks
                        if o.get("image_id") == "11" and o.get("spawned_tid") in launched)
    if len(oks) != CORE_IMAGE_SPAWNS + LIFE_LAUNCHES:
        fails.append(f"SPAWN: {len(oks)} successful NR 29 spawns, expected "
                     f"{CORE_IMAGE_SPAWNS + LIFE_LAUNCHES} (the core image's {CORE_IMAGE_SPAWNS} and the witness's "
                     f"{LIFE_LAUNCHES} launches)")
    if len(launched) != LIFE_LAUNCHES or witness_ok != launched:
        fails.append(f"SPAWN: the witness's launches {launched} are not each an image-11 NR 29 spawn ({witness_ok})")
    d29 = [x.strip() for x in lines if x.startswith(DISPATCH + "nr=29 ")]
    ok29 = [x for x in d29 if re.fullmatch(DISPATCH + r"nr=29 cpu=\d+ result=ok", x)]
    err29 = [i for i, x in enumerate(lines) if x.startswith(DISPATCH + "nr=29 ") and "result=handled_err" in x]
    if len(ok29) != CORE_IMAGE_SPAWNS + LIFE_LAUNCHES or len(err29) != 1 or len(d29) != len(ok29) + 1:
        fails.append(f"SPAWN: NR 29 dispatches ok={len(ok29)} handled_err={len(err29)} total={len(d29)}, expected "
                     f"{CORE_IMAGE_SPAWNS + LIFE_LAUNCHES} ok and exactly one refusal")
    else:
        j = err29[0]
        if not lines[j].strip().endswith(f"result=handled_err code={NR29_REFUSED}"):
            fails.append(f"SPAWN: the NR 29 refusal is not InvalidArgs: {lines[j].strip()}")
        use = [i for i, x in enumerate(lines) if "VL1_GRANT_USE " in x and "image_id=14 " in x]
        exp = [i for i, x in enumerate(lines) if "msg=VL1_PM_SPAWN_REFUSED_EXPECTED " in x]
        after = [i for i in exp if i > j]
        if len(exp) != LIFE_FAILED or len(use) != 1 or not after or not (use[0] < j < after[0]):
            fails.append(f"SPAWN: the NR 29 refusal (line {j}) is not PM's refused image-14 use "
                         f"(use {use}; PM's expected refusals {exp}, one per failed handoff "
                         f"expected: {LIFE_FAILED})")
    n12, n16 = fork_exit(lines, init, c, fails)
    facts.update(nr12=n12, nr16=n16, nr29_ok=len(oks), nr29_refused=len(err29))
    return fails, facts


ST1_REPLACEMENTS = (("ST1_BACKEND_REPLACE", "9"), ("ST1_CACHE_REPLACE", "8"))


def st1(lines):
    fails, facts = [], {}
    begin = one(user(lines, "ST1_BEGIN"), "ST1_BEGIN", fails)
    done = one([r for r in user(lines, "ST1_WITNESS_DONE")], "ST1_WITNESS_DONE", fails)
    owner = one(user(lines, "ST1_OWNER_EXIT"), "ST1_OWNER_EXIT", fails)
    cex = one(user(lines, "ST1_CHILD_EXIT"), "ST1_CHILD_EXIT", fails)
    reps = [one(user(lines, tag), tag, fails) for tag, _ in ST1_REPLACEMENTS]
    if None in (begin, done, owner, cex) or None in reps:
        return [f"WITNESS: {x}" for x in fails], facts
    init, c = begin[0], owner[1].get("child")
    facts.update(init=init, owner_child=c)
    if done[0] != init or done[1].get("ok") != "1":
        fails.append(f"WITNESS: ST1_WITNESS_DONE {done} is not init's ok=1")
    if owner[0] != init or cex[0] != c:
        fails.append(f"WITNESS: the owner parent {owner[0]} / child exit {cex[0]} are not init {init} / child {c}")
    # SPAWN: the core five and the two replacements, each the image its step names.
    oks = kernel(lines, "SPAWN_FROM_MO_OK ")
    if len(oks) != CORE_IMAGE_SPAWNS + len(ST1_REPLACEMENTS):
        fails.append(f"SPAWN: {len(oks)} successful NR 29 spawns, expected "
                     f"{CORE_IMAGE_SPAWNS + len(ST1_REPLACEMENTS)} (the core image's {CORE_IMAGE_SPAWNS} and the "
                     f"witness's replacement block service and blkcache)")
    for (tag, image), rec in zip(ST1_REPLACEMENTS, reps):
        t = rec[1].get("new_tid")
        if rec[0] != init or [o.get("image_id") for o in oks if o.get("spawned_tid") == t] != [image]:
            fails.append(f"SPAWN: {tag} new_tid={t} is not one image-{image} NR 29 spawn by init's step")
    d29 = [x.strip() for x in lines if x.startswith(DISPATCH + "nr=29 ")]
    ok29 = [x for x in d29 if re.fullmatch(DISPATCH + r"nr=29 cpu=\d+ result=ok", x)]
    if len(d29) != len(ok29) or len(ok29) != CORE_IMAGE_SPAWNS + len(ST1_REPLACEMENTS):
        fails.append(f"SPAWN: NR 29 dispatches ok={len(ok29)} total={len(d29)}, expected "
                     f"{CORE_IMAGE_SPAWNS + len(ST1_REPLACEMENTS)}, all ok")
    n12, n16 = fork_exit(lines, init, c, fails)
    # NR 6: blkcache's one parked call, in the queue step.
    bc = next((f.get("child_tid") for t, f in user(lines, "INIT_BLKCACHE_SPAWN_V5_CALL_RETURN") if t == init), None)
    d6 = [x.strip() for x in lines if x.startswith(DISPATCH + "nr=6 ")]
    qb = next((i for i, x in enumerate(lines) if "msg=ST1_QUEUE_BEGIN " in x), None)
    qe = next((i for i, x in enumerate(lines) if "msg=ST1_QUEUE " in x), None)
    parks = [i for i, x in enumerate(lines) if x.startswith("IPCCALL_PARK_SPLIT_PUBLISHED ")]
    bc_parks = [i for i in parks if kv(lines[i]).get("tid") == bc]
    # NR 6 prints a split dispatch on two post-work routes, each tied to its own route record:
    # `finalized=0` is a call parked on a full endpoint (IPCCALL_PARK_SPLIT_PUBLISHED; exactly one,
    # blkcache's), `finalized=1` a call delivered to a receiver blocked on another CPU
    # (IPCCALL_DELIVER_SPLIT_OK; timing decides whether any call takes it). No other NR 6 line.
    parked6 = [x for x in d6 if re.fullmatch(DISPATCH + r"nr=6 cpu=\d+ result=post_work_committed finalized=0", x)]
    deliv6 = [x for x in d6 if re.fullmatch(DISPATCH + r"nr=6 cpu=\d+ result=post_work_committed finalized=1", x)]
    delivers = [x for x in lines if x.startswith("IPCCALL_DELIVER_SPLIT_OK ")]
    if len(parked6) != 1 or len(parked6) + len(deliv6) != len(d6) or len(deliv6) != len(delivers):
        fails.append(f"PARK: NR 6 dispatches {d6}: expected exactly blkcache's one parked call and one "
                     f"`finalized=1` line per IPCCALL_DELIVER_SPLIT_OK ({len(delivers)})")
    if len(parks) != 1 or len(bc_parks) != 1 or qb is None or qe is None or not (qb < bc_parks[0] < qe):
        fails.append(f"PARK: parked calls at {parks} (blkcache {bc}: {bc_parks}) are not one park of blkcache "
                     f"inside the queue step ({qb}..{qe})")
    # NR 31: PM's one reap of the owner child.
    d31 = [x.strip() for x in lines if x.startswith(DISPATCH + "nr=31 ")]
    fin31 = [x for x in lines if x.strip() == "RISCV_SPLIT_FINALIZE_OK nr=31 result=ok"]
    reaps = [f for t, f in user(lines, "PM_ST1_REAP_EXITED_CHILD")]
    if len(d31) != 1 or not re.fullmatch(DISPATCH + r"nr=31 cpu=\d+ result=ok", d31[0] if d31 else "") or len(fin31) != 1:
        fails.append(f"REAP: NR 31 dispatches {d31} ({len(fin31)} finalized), expected exactly one `result=ok`")
    if [(f.get("tid"), f.get("sender_tid"), f.get("status")) for f in reaps] != [(c, init, "0")]:
        fails.append(f"REAP: PM reaps {[(f.get('tid'), f.get('status')) for f in reaps]}, expected exactly the owner "
                     f"child {c} for init, status 0")
    facts.update(nr12=n12, nr16=n16, nr29_ok=len(oks), nr6=len(d6), nr31=len(d31))
    return fails, facts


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


def seal_rule(lines, init, mount_b, refuse, fails):
    """VFS-RING1 recovery (nineteenth commit): init's one VP1_SEAL, well formed and consistent.
    Every image owes result=ok, except the refusal control, whose injected refusals reach the
    clients (`refuse_rule` requires them), so its seal may be result=fail."""
    raw = [m for m in (re.search(r"USER_LOG tid=(\d+) msg=VP1_SEAL(?: (.*))?$", x) for x in lines) if m]
    if len(raw) != 1:
        fails.append(f"WITNESS: VP1_SEAL: {len(raw)} records, expected exactly 1")
        return
    t, body = raw[0].group(1), (raw[0].group(2) or "").strip()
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


def refuse_rule(lines, refuse, tasks, settle_t, vfs_eps, fails, facts):
    """VFS-RING1 recovery (nineteenth commit): the refusal control's injected refusal, and only
    there. The control's kernel (`nc-nr6-waiter-refuse`, src/kernel/syscall_split.rs) answers an
    NR 6 whose receiver changed state with the pre-repair WouldBlock: one
    `IPCCALL_QUEUED_SPLIT_ORDERING tid=T endpoint=E reason=waiter_appeared found=F
    result=would_block`, then that call's `IPCCALL_QUEUED_SPLIT_REFUSED reason=waiter_ordering
    tid=T endpoint=E ... err=WouldBlock result=ok`; no other kernel prints either. On the control,
    every such refusal pairs, per task and in order, with its ordering record, each is by one of
    the benchmark's own `tasks`, and at least one is the settle thread's own call to an endpoint
    VFS's dispatcher receives on, refused at found=receiver_not_claimable (the disputed
    interleaving). A control boot without it never exercised the refusal. Any other image owes
    none."""
    orders = [(i, kv(x)) for i, x in enumerate(lines) if x.startswith("IPCCALL_QUEUED_SPLIT_ORDERING ")]
    refs = [(i, kv(x)) for i, x in enumerate(lines) if x.startswith("IPCCALL_QUEUED_SPLIT_REFUSED ")
            and kv(x).get("reason") == "waiter_ordering"]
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
            nxt = os_[k + 1][0] if k + 1 < len(os_) else len(lines)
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


def settle_exit(lines, init, taken, fails, facts):
    """VFS-RING1 recovery (eighteenth commit): the claimed-receiver witness's second caller runs
    on a thread its client spawns (crates/yarm-fs-servers/src/fs/ramfs/settle_pair.rs), and that
    thread exits once. Its one NR 16 is owed only by an image verified as `nr6-settle-witness`, and
    only by the thread init names in its unique `VR1_SETTLE_PAIR_SECOND ... thread=T ... spawned=1`
    (a TID is a boot's, never a constant), with the kernel's own exit records for T and code 0.
    Returns [T] (the extra exit), or [] when it cannot be tied."""
    rec = [f for t, f in user(lines, "VR1_SETTLE_PAIR_SECOND") if t == init]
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
    mine = []
    for x in lines:
        if x.startswith(DISPATCH + "nr=16 ") and kv(x).get("outgoing") == t:
            m = re.fullmatch(DISPATCH + r"nr=16 cpu=(\d+) result=queue_advance_committed outgoing=(\d+) "
                             r"captured=0 committed=0 a0=\d+", x.strip())
            mine.append(m.group(1) if m else None)
    if len(mine) != 1 or mine[0] is None:
        fails.append(f"SETTLE_EXIT: the settle thread {t} has {len(mine)} NR 16 dispatches "
                     f"(cpus {mine}), expected exactly one `queue_advance_committed ... captured=0 committed=0`")
    else:
        exit_records(lines, t, mine[0], fails, "SETTLE_EXIT")
    return [t]


def perf(lines, settle=False, refuse=False):
    fails, facts = [], {}
    begin = one(user(lines, "VP1_BEGIN"), "VP1_BEGIN", fails)
    seal = one(user(lines, "VP1_SEAL"), "VP1_SEAL", fails)
    mb = one(user(lines, "VP1_MOUNT_B"), "VP1_MOUNT_B", fails)
    clients = user(lines, "VP1_CLIENT")
    if None in (begin, seal, mb):
        return [f"WITNESS: {x}" for x in fails], facts
    init = begin[0]
    seal_rule(lines, init, mb[1].get("tid"), refuse, fails)
    if mb[0] != init or mb[1].get("status") != "0":
        fails.append(f"WITNESS: VP1_MOUNT_B {mb} is not init's status=0")
    tids = [mb[1].get("tid")] + [f.get("tid") for t, f in clients if t == init]
    facts.update(init=init, spawned=",".join(str(x) for x in tids))
    if len(tids) != PERF_SPAWNS or len(set(tids)) != PERF_SPAWNS:
        fails.append(f"SPAWN: init named {tids}, expected mount B and three distinct clients")
    # VFS-SESSION1: the clients init's witnesses start and let exit, and its full-queue repetitions.
    exited = [f.get(k) for t, f in user(lines, "VS1_ABANDON") if t == init and f.get("mode") == "exit"
              for k in ("x_tid", "y_tid")]
    exited += [f.get("x_tid") for t, f in user(lines, "VS1_D_EXIT") if t == init]
    # VFS-RING1: the queue-pair witness's owner-exit client, and its one fork (a client forks; the
    # child writes into the inherited ring and exits).
    exited += [f.get("x_tid") for t, f in user(lines, "VR1_EXIT") if t == init]
    ring_forks = user(lines, "VR1_FORK_PARENT")
    full_reps = [f for t, f in user(lines, "VS1_FULL_D") if t == init and f.get("part") == "1"]
    vfs = {t for t, _ in user(lines, "VFS_SRV_ENTRY")} | {f.get("tid") for _, f in user(lines, "VFS_LANE_START")}
    if None in exited or len(set(exited)) != len(exited) or set(exited) & set(tids):
        fails.append(f"SPAWN: init named exited clients {exited}, expected distinct new clients")
    want = CORE_IMAGE_SPAWNS + PERF_SPAWNS + len(exited)
    oks = kernel(lines, "SPAWN_FROM_MO_OK ")
    if len(oks) != want:
        fails.append(f"SPAWN: {len(oks)} successful NR 29 spawns, expected {want} (the core image's "
                     f"{CORE_IMAGE_SPAWNS}, mount B, three clients and {len(exited)} exited clients)")
    for t in tids + exited:
        if [o.get("image_id") for o in oks if o.get("spawned_tid") == t] != ["11"]:
            fails.append(f"SPAWN: {t} is not exactly one image-11 NR 29 spawn")
    d29 = [x.strip() for x in lines if x.startswith(DISPATCH + "nr=29 ")]
    ok29 = [x for x in d29 if re.fullmatch(DISPATCH + r"nr=29 cpu=\d+ result=ok", x)]
    if len(d29) != len(ok29) or len(ok29) != want:
        fails.append(f"SPAWN: NR 29 dispatches ok={len(ok29)} total={len(d29)}, expected {want}, all ok")
    d6 = [x.strip() for x in lines if x.startswith(DISPATCH + "nr=6 ")]
    deliv6 = [x for x in d6 if re.fullmatch(DISPATCH + r"nr=6 cpu=\d+ result=post_work_committed finalized=1", x)]
    park6 = [x for x in d6 if re.fullmatch(DISPATCH + r"nr=6 cpu=\d+ result=post_work_committed finalized=0", x)]
    delivers = [x for x in lines if x.startswith("IPCCALL_DELIVER_SPLIT_OK ")]
    parks = [kv(x) for x in lines if x.startswith("IPCCALL_PARK_SPLIT_PUBLISHED ")]
    if len(deliv6) + len(park6) != len(d6) or len(deliv6) != len(delivers) or len(park6) != len(parks) \
            or len(parks) != len(full_reps) or any(p.get("tid") not in vfs for p in parks):
        fails.append(f"DELIVER: NR 6 dispatches {len(d6)} ({len(deliv6)} `finalized=1`, {len(park6)} "
                     f"`finalized=0`) for {len(delivers)} IPCCALL_DELIVER_SPLIT_OK and parked calls by "
                     f"{[p.get('tid') for p in parks]}: expected one `finalized=1` per delivery and one park by "
                     f"a VFS thread {sorted(vfs)} per full-queue repetition ({len(full_reps)})")
    fork_children = []
    if not ring_forks:
        if any(x.startswith(DISPATCH + "nr=12 ") for x in lines):
            fails.append("FORK/EXIT: an NR 12 dispatch in a benchmark boot, which never forks")
    else:
        # VFS-RING1: exactly one fork, by the client that logged it, of the child it names.
        if len(ring_forks) != 1:
            fails.append(f"FORK: {len(ring_forks)} VR1_FORK_PARENT lines, expected 1")
        parent, pf = ring_forks[0]
        child = pf.get("child")
        if parent not in tids:
            fails.append(f"FORK: the forking task {parent} is not one of init's clients {tids}")
        d12 = [x.strip() for x in lines if x.startswith(DISPATCH + "nr=12 ")]
        if len(d12) != 1 or not re.fullmatch(DISPATCH + r"nr=12 cpu=\d+ result=ok", d12[0]):
            fails.append(f"FORK: NR 12 dispatches {d12}, expected exactly one `result=ok`")
        txn = kernel(lines, "FORK_TXN_COMMITTED ")
        if [(x.get("parent_tid"), x.get("child_tid")) for x in txn] != [(parent, child)]:
            fails.append(f"FORK: committed forks {[(x.get('parent_tid'), x.get('child_tid')) for x in txn]}, "
                         f"expected exactly {parent} forking {child}")
        fork_children = [child]
    settle_t = (settle_exit(lines, init, set(tids) | set(exited) | set(fork_children), fails, facts)
                if settle else [])
    vfs_tid = [t for t, _ in user(lines, "VFS_SRV_ENTRY")]
    vfs_eps = {kv(x).get("endpoint") for x in lines if x.startswith("D2_RECV_WAITER_PUBLISH ")
               and len(vfs_tid) == 1 and kv(x).get("tid") == vfs_tid[0]}
    refuse_rule(lines, refuse, {init} | set(tids) | set(exited) | set(fork_children) | set(settle_t),
                settle_t[0] if settle_t else None, vfs_eps, fails, facts)
    out16 = sorted(kv(x).get("outgoing") for x in lines if x.startswith(DISPATCH + "nr=16 "))
    if out16 != sorted(exited + fork_children + settle_t):
        fails.append(f"FORK/EXIT: NR 16 dispatches by {out16}, expected exactly one by each exited client "
                     f"{sorted(exited)}, fork child {fork_children}"
                     + (f" and the settle thread {settle_t}" if settle else ""))
    facts.update(nr29_ok=len(oks), nr6=len(d6), exited=",".join(exited) or "-", parks=len(parks),
                 settle_witness=int(bool(settle)))
    return fails, facts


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


def _perf_synthetic():
    D = DISPATCH
    u = lambda tid, m: f"USER_LOG tid={tid} msg={m}"
    L = []
    for i, t in ((7, 10003), (8, 10004), (9, 10005), (11, 10006), (12, 10007)):
        L += [f"SPAWN_FROM_MO_OK image_id={i} spawned_tid={t}", f"{D}nr=29 cpu=0 result=ok"]
    L += [u(1, "VP1_BEGIN a_tid=10006 clients=3"),
          "SPAWN_FROM_MO_OK image_id=11 spawned_tid=10008", f"{D}nr=29 cpu=1 result=ok",
          u(1, "VP1_MOUNT_B tid=10008 status=0 reason=reply")]
    for i, t in enumerate((10009, 10010, 10011)):
        L += [f"SPAWN_FROM_MO_OK image_id=11 spawned_tid={t}", f"{D}nr=29 cpu=0 result=ok",
              u(1, f"VP1_CLIENT idx={i} tid={t} send_cap=6555{i} setup_sent=1")]
    L += ["IPCCALL_DELIVER_SPLIT_OK tid=10009 endpoint=4 waiter_tid=10002 reply_cap=65563 record_index=1 "
          "record_generation=9 len=50 result=ok", f"{D}nr=6 cpu=0 result=post_work_committed finalized=1",
          u(1, "VP1_SEAL result=ok fails=0 b_tid=10008 a_tid=10006")]
    return L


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
    _, facts = fd(ln)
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
                     f"{DISPATCH}nr=6 cpu=1 result=post_work_committed finalized=1"]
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
    vs = list(pg[:-1]) + ["USER_LOG tid=10002 msg=VFS_SRV_ENTRY",
                          "USER_LOG tid=10002 msg=VFS_LANE_START lane=1 tid=10020 reply_ep=7 instance=3"]
    for rep in range(3):
        vs += [f"USER_LOG tid=1 msg=VS1_FULL_D rep={rep} part=1 flood_accepted=8 full=1 vfs_in_send=1",
               f"IPCCALL_PARK_SPLIT_PUBLISHED tid=10020 endpoint=21 endpoint_generation=1 reply_cap=9 "
               f"record_generation={rep} result=blocking_publication_pending",
               f"{D}nr=6 cpu=0 result=post_work_committed finalized=0"]
    for t in (10030, 10031, 10032):
        vs += [f"SPAWN_FROM_MO_OK image_id=11 spawned_tid={t}", f"{D}nr=29 cpu=0 result=ok",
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
           f"{D}nr=12 cpu=1 result=ok",
           "USER_LOG tid=10011 msg=VR1_FORK_PARENT child=10040 err=0 head0=0",
           f"{D}nr=16 cpu=0 result=queue_advance_committed outgoing=10040 captured=0 committed=0 a0=0",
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
    f, facts = perf(se, settle=True)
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
    vfs_lines = ["USER_LOG tid=10002 msg=VFS_SRV_ENTRY",
                 "D2_RECV_WAITER_PUBLISH endpoint=4 tid=10002 asid=3 recv_cap=4295032836"]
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
    f, facts = perf(rf, settle=True, refuse=True)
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
    if argv[:1] == ["fd"] and len(argv) == 2:
        return report(FD, *fd(load(argv[1])))
    if argv[:1] == ["mount"] and len(argv) == 2:
        return report(MOUNT, *mount(load(argv[1])))
    if argv[:1] == ["life"] and len(argv) == 2:
        return report(LIFE, *life(load(argv[1])))
    if argv[:1] == ["st1"] and len(argv) == 2:
        return report(ST1, *st1(load(argv[1])))
    if argv[:1] == ["perf"] and len(argv) == 4 and argv[2] == "--binding":
        settle, f = settle_witness(argv[3])
        refuse, g = refuse_control(argv[3])
        if settle is None or refuse is None:
            return report(PERF, f + g, {})
        return report(PERF, *perf(load(argv[1]), settle, refuse))
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
