#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""IPC-SEAL1 — a transcription of ONE `DirectAckStore` slot (src/kernel/direct_ack_store.rs @ ddcfb4f9)
and of the NR 6 drain's restore step (ipccall_direct_txn.rs:141-149, :345-351), used to check the
audit's accounting and ownership claims without a kernel build.

Transcribed transitions (state, counters) — line numbers are direct_ack_store.rs:
  reserve  643-704  Vacant|Consumed|Released -> Reserved; reserves++, live++.  Reserved|Committed
                    -> refuse, endpoint_live_refusals++ (`EndpointAlreadyLive`).
  commit   717-760  Reserved -> Committed (new seq, fields stored); commits++.
  cancel   768-789  Reserved -> Vacant; cancels++, live--.
  consume  798-894  Committed -> Consumed; consumes++, live--; returns (fields, seq).
  release  921-999  Committed+same waiter -> Released; releases++, live--.
                    Consumed -> NO STATE CHANGE, releases_after_consume++ (`AlreadyConsumed`).
                    Released -> duplicate_release++.  Reserved -> not_committed++.
  restore 1006-1032 Consumed with the same seq -> Committed; live++.  (No counter, no waiter check.)

`settle` is ipccall_direct_txn.rs:345 — the drain later calls `restore` iff the check passed.
The model is deliberately one slot: the store is one slot per endpoint index.
"""
import itertools
import random
import sys

VACANT, RESERVED, COMMITTED, CONSUMED, RELEASED = "Vacant Reserved Committed Consumed Released".split()


class Slot:
    def __init__(self, with_restore_counter=False):
        self.state = VACANT
        self.seq = 0
        self.fields = None
        self.waiter = None
        self.next_seq = 1
        self.c = dict(reserves=0, commits=0, cancels=0, consumes=0, releases=0, rel_after_consume=0,
                      live=0, endpoint_live=0, duplicate_release=0, not_committed=0, restores=0)
        self.count_restores = with_restore_counter

    # -- store operations ------------------------------------------------------------------
    def reserve(self, waiter):
        if self.state in (RESERVED, COMMITTED):
            self.c["endpoint_live"] += 1
            return False
        self.state, self.waiter = RESERVED, waiter
        self.c["reserves"] += 1
        self.c["live"] += 1
        return True

    def commit(self, fields):
        assert self.state == RESERVED
        self.state, self.fields, self.seq = COMMITTED, fields, self.next_seq
        self.next_seq += 1
        self.c["commits"] += 1
        return self.seq

    def cancel(self):
        assert self.state == RESERVED
        self.state = VACANT
        self.c["cancels"] += 1
        self.c["live"] -= 1

    def consume(self):
        if self.state != COMMITTED:
            return None
        self.state = CONSUMED
        self.c["consumes"] += 1
        self.c["live"] -= 1
        return (self.fields, self.seq)

    def release(self, waiter):
        if self.state == VACANT:
            return "Absent"
        if self.state == CONSUMED:
            self.c["rel_after_consume"] += 1
            return "AlreadyConsumed"
        if self.state == RELEASED:
            self.c["duplicate_release"] += 1
            return "AlreadyReleased"
        if self.state == RESERVED:
            self.c["not_committed"] += 1
            return "NotCommitted"
        if self.waiter != waiter:
            return "ForeignWaiter"
        self.state = RELEASED
        self.c["releases"] += 1
        self.c["live"] -= 1
        return "Released"

    def restore(self, seq):
        if self.state == CONSUMED and self.seq == seq:
            self.state = COMMITTED
            self.c["live"] += 1
            if self.count_restores:
                self.c["restores"] += 1
            return True
        return False

    # -- the seal's identities -------------------------------------------------------------
    def excess(self):
        c = self.c
        return c["consumes"] + c["releases"] + c["cancels"] + c["live"] - c["reserves"]

    def no_orphaned_lease(self):
        return self.excess() == 0

    def corrected_identity(self):
        c = self.c
        return c["reserves"] + c["restores"] == c["consumes"] + c["releases"] + c["cancels"] + c["live"]


class World:
    """One server blocking on one endpoint; senders deliver through the ack (direct) or not."""

    def __init__(self, with_restore_counter=False):
        self.s = Slot(with_restore_counter)
        self.blocked = False          # is the server's waiter published?
        self.recv_gen = 0             # which receive the server is blocked in
        self.buf = None               # that receive's destination descriptor

    def server_blocks(self, buf):
        self.recv_gen += 1
        self.blocked, self.buf = True, buf
        if self.s.reserve("server"):
            self.s.commit({"recv_gen": self.recv_gen, "payload_ptr": buf})

    def waiter_removed(self):         # the one centralized waiter-removal primitive
        assert self.blocked
        self.blocked = False
        self.s.release("server")

    def still_blocked(self):          # direct_server_exact_still_blocked (no recv_gen in the ack)
        return self.blocked


def scenario(name, steps, restore_counter=False):
    w = World(restore_counter)
    log = []
    for st in steps:
        log.append(st(w) or "")
    return w, log


def run_fixed():
    out = []

    def rec(name, w, extra=""):
        c = w.s.c
        out.append(f"{name}\texcess={w.s.excess()}\tconsume-rac={c['consumes'] - c['rel_after_consume']}"
                   f"\tno_orphan={int(w.s.no_orphaned_lease())}\tcorrected={int(w.s.corrected_identity())}"
                   f"\tendpoint_live={c['endpoint_live']}\tlive={c['live']}\tstate={w.s.state}\t{extra}")

    # M1 ordinary direct delivery: consume, deliver, waiter removed (release after consume).
    w = World(True)
    w.server_blocks("A"); w.s.consume(); w.waiter_removed()
    rec("M1_direct_ok", w)

    # M2 RecordFull hand-off (syscall_split.rs:7940): consume, txn declines pre-claim, server still
    # blocked -> restore; the queued lane then delivers to the blocked waiter (waiter removed).
    w = World(True)
    w.server_blocks("A"); _, seq = w.s.consume()
    assert w.still_blocked(); w.s.restore(seq); w.waiter_removed()
    rec("M2_recordfull_restore_then_queued_delivery", w)

    # M3 same, but the server is gone when settle checks -> discard (no restore).
    w = World(True)
    w.server_blocks("A"); _, seq = w.s.consume(); w.waiter_removed()
    if w.still_blocked():
        w.s.restore(seq)
    rec("M3_discard_server_gone", w)

    # M4 F3 claim lost: settle check passes, a COMPETING delivery removes the waiter, THEN the drain
    # restores (release-before-restore). The server re-blocks in a NEW receive with buffer "B".
    w = World(True)
    w.server_blocks("A"); fields, seq = w.s.consume()
    ok = w.still_blocked()            # check: true (competitor has claimed but not yet removed)
    w.waiter_removed()                # competitor's delivery removes the waiter: AlreadyConsumed
    if ok:
        w.s.restore(seq)              # drain re-arms by seq alone
    orphan = w.s.state == COMMITTED and not w.blocked
    w.server_blocks("B")              # reserve refused: EndpointAlreadyLive (the overwrite fuse)
    got = w.s.consume()               # the next NR 6 sender
    stale = got is not None and got[0]["recv_gen"] != w.recv_gen
    rec("M4_release_before_restore", w,
        f"orphan_after_restore={int(orphan)} consumed_recv_gen={got[0]['recv_gen'] if got else None} "
        f"current_recv_gen={w.recv_gen} payload_ptr={got[0]['payload_ptr'] if got else None} "
        f"current_buf={w.buf} stale_descriptor={int(stale)}")

    # M5 restore-before-release (the benign order of M4).
    w = World(True)
    w.server_blocks("A"); _, seq = w.s.consume()
    w.s.restore(seq); w.waiter_removed(); w.server_blocks("B")
    rec("M5_restore_before_release", w)

    # M6 removal while Reserved (the not_committed fuse): publisher's re-verify fails -> cancel.
    w = World(True)
    w.blocked = True; w.s.reserve("server"); w.blocked = False; w.s.release("server"); w.s.cancel()
    rec("M6_removal_while_reserved", w, f"not_committed={w.s.c['not_committed']}")
    return out


def explore(n=20000, seed=1):
    """Random interleavings of {block, direct consume (+restore or deliver), competing removal}.
    Claims checked on every run: (a) the corrected identity always holds; (b) excess == number of
    successful restores; (c) a live COMMITTED slot without a blocked server arises only after a
    release that observed CONSUMED followed by a restore of that same seq."""
    rnd = random.Random(seed)
    viol = {"corrected": 0, "excess_vs_restores": 0, "orphan_without_release_before_restore": 0}
    orphans = 0
    for _ in range(n):
        w = World(True)
        pending = []                  # (seq, decided_restore)
        rbr = False
        for _ in range(rnd.randint(1, 12)):
            op = rnd.choice("bcrdx")
            if op == "b" and not w.blocked:
                w.server_blocks(rnd.choice("AB"))
            elif op == "c":
                got = w.s.consume()
                if got:
                    pending.append((got[1], w.still_blocked()))
            elif op == "r" and pending:
                seq, ok = pending.pop(0)
                if ok:
                    before = w.s.state
                    if w.s.restore(seq) and not w.blocked:
                        rbr = True
            elif op == "d" and w.blocked:
                w.waiter_removed()
            elif op == "x" and pending:
                pending.pop(0)        # delivered: the direct path completed, waiter removed later
                if w.blocked:
                    w.waiter_removed()
        if not w.s.corrected_identity():
            viol["corrected"] += 1
        if w.s.excess() != w.s.c["restores"]:
            viol["excess_vs_restores"] += 1
        if w.s.state == COMMITTED and not w.blocked:
            orphans += 1
            if not rbr:
                viol["orphan_without_release_before_restore"] += 1
    return n, orphans, viol


def main():
    for line in run_fixed():
        print("ACK_MODEL " + line)
    n, orphans, viol = explore()
    ok = all(v == 0 for v in viol.values())
    print(f"ACK_MODEL_EXPLORE runs={n} orphan_runs={orphans} violations={viol} result={'ok' if ok else 'fail'}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
