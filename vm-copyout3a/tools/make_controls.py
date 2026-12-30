#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""Write the one-change controls of VM-COPYOUT3A as patches against a clean checkout, the test each must fail and
the assertion it must fail there. usage: make_controls.py TREE OUTDIR   (TREE is left clean; the assertions go to tools/expected-failures.txt)"""
import subprocess, sys
tree, out = sys.argv[1:3]
QW, IS, RT, DT, CL, HAL = "src/kernel/boot/queued_wake.rs", "src/kernel/boot/ipc_state.rs", "src/runtime.rs", "src/kernel/ipccall_direct_txn.rs", "src/kernel/boot/capability_lifecycle_state.rs", "src/arch/hal.rs"
def sub(path, a, b, n=1):
    p = f"{tree}/{path}"; s = open(p).read()
    assert s.count(a) == n, (path, s.count(a), a); open(p, "w").write(s.replace(a, b))
CONTROLS = []
def control(*tests):
    def add(f): CONTROLS.append((f, tests)); return f
    return add
@control(("q1_a_deadline_before_the_answer", "an old wake changed a later wait"), ("q1_a_collected_deadline_before_the_answer", "an old wake changed a later wait"), ("q1_the_endpoint_is_replaced", "assertion `left == right` failed: Legacy at queued_wake_seen"))
def wake_by_identity():
    "Q1, as on the base: the wake asks for the thread and not for the wait"
    sub(QW, "                if ipc.endpoint_waiter_record(endpoint_idx) != Some(*record) {\n                    return None;\n                }\n", "")
    sub(QW, "                && t.blocked_recv_generation == record.wait_generation\n                && t.claimed_recv_generation != Some(record.wait_generation)\n", "")
@control(("q2_legacy_receiver_and_a_full_level", "nobody queues its receiver"), ("q2_the_released_place_is_taken", "nobody queues its receiver"))
def wait_ends_without_a_place():
    "Q2, as on the base: the wait ends although there is no place"
    sub(QW, "            if self.owe_queued_wake_split(endpoint_idx, &record) {\n", "            if self.end_receive_for_queued_message_split(endpoint_idx, &record).is_some() {\n")
@control(("q2_legacy_receiver_and_a_full_cpu", "nobody queues its receiver"), ("q2_others_while_there_is_no_place", "nobody queues the receiver"))
def owed_and_not_paid():
    "the scan does not pay what is owed"
    sub(RT, "        self.pay_owed_queued_wakes_split(cpu, &owed);\n", "        let _ = &owed;\n")
@control(("q1_a_later_message_does_not_pass", "assertion `left == right` failed: Appeared at queued_wake_seen"))
def delivery_passes_the_queue():
    "a receive beside a queued message can be claimed"
    sub(IS, "            .is_some_and(|ep| kernel_ref(ep).queued() > 0)\n        {\n            return None;\n", "            .is_some_and(|ep| kernel_ref(ep).queued() == usize::MAX)\n        {\n            return None;\n")
@control(("q1_a_deadline_before_the_answer", "a call that is answered expires"), ("q2_a_deadline_while_there_is_no_place", "Reply(false): neither its deadline nor"))
def reply_leaves_the_call_open():
    "a queued reply does not settle the call"
    sub(IS, "        DirectReplyTerminalClaim::Won(owner) => Some(owner),\n        DirectReplyTerminalClaim::Lost(_) => return Err(KernelError::WrongObject),\n", "        DirectReplyTerminalClaim::Won(owner) => {\n            let cell = ipc.reply_terminal_ownership.get(record_index);\n            let _ = cell.map(|c| c.release_terminal_if_retryable(&owner));\n            None\n        }\n        DirectReplyTerminalClaim::Lost(_) => return Err(KernelError::WrongObject),\n")
@control(("control_q2_a_reply_that_is_not_accepted_can_be_sent_again", "assertion `left == right` failed: Two grant=false"), ("a_full_queue_nr7_is_refused_before_the_first_write_and_never_after", "Err(EnqueueRejected(QueueFull))"))
def direct_place_last():
    "as on the base: a direct reply finds the queue full after its slots are gone"
    sub(DT, "        let mut place = self.reserve_ipc_wake_split(ack.caller.tid.0, self.executing_cpu_split());\n        if place.is_none() {\n", "        let mut place = self.reserve_ipc_wake_split(ack.caller.tid.0, self.executing_cpu_split());\n        if place.is_none() && lease_commit_seq == u64::MAX {\n")
@control(("a_full_queue_nr6_is_refused_before_the_first_write_and_never_after", "the promised place"), ("a_full_queue_nr7_is_refused_before_the_first_write_and_never_after", "the promised place"))
def promise_not_used():
    "the final enqueue of a direct route asks for room beside its promise"
    sub(RT, "                let priority = match place.take_if(|p| p.home == cpu) {\n", "                let priority = match place.take_if(|p| p.home == cpu && tid == u64::MAX) {\n")
@control(("a_revoke_report_wakes_its_receiver_with_an_answer", "assertion `left == right` failed: TwoPlain claimed=false"))
def report_wakes_by_number():
    "as on the base: the revoke report wakes a thread by its number"
    sub(CL, "        self.wake_waiter_for_endpoint_split(self.current_cpu_split_read(), endpoint_idx)\n", "        if let Some(w) = self.with_ipc_split_mut(|ipc| ipc.take_endpoint_waiter(endpoint_idx)) {\n            let _ = self.wake_tid_to_runnable_split(self.current_cpu_split_read(), w.tid);\n        }\n        Ok(())\n")
@control(("q1_the_receiver_ends", "it does not run again"))
def ended_thread_is_queued():
    "the promised place is used for a thread that has ended"
    sub(RT, "                    && matches!(t.status, S::Exited(_) | S::Faulted | S::Dead)\n", "                    && matches!(t.status, S::Exited(_) | S::Faulted | S::Dead)\n                    && t.tid.0 == u64::MAX\n")
@control(("v1_a_page_whose_invalidation_is_under_way", "was told that its message is there and read the old page"))
def copy_under_way_not_counted():
    "V1, as on the base: a root is kept while a private copy is under way"
    sub(HAL, "    PRIVATE_COPIES_UNDER_WAY.load(core::sync::atomic::Ordering::Acquire) != 0\n", "    PRIVATE_COPIES_UNDER_WAY.load(core::sync::atomic::Ordering::Acquire) == usize::MAX\n")
# Those of VM-COPYOUT3 whose mechanism this pass touches.
PD = "src/kernel/boot/parked_delivery.rs"
@control(('legacy_nr2_is_woken', 'a sleeper without saved state is taken for one that a delivery holds'))
def inferred_claim():
    "L1, as on the base: a missing saved state means claimed"
    sub(IS, "                && t.claimed_recv_generation == Some(record.wait_generation)\n", "                && t.blocked_recv_state.is_none()\n")
    sub(QW, "                && t.claimed_recv_generation != Some(record.wait_generation)\n", "                && t.blocked_recv_state.is_some()\n")
@control(('p1_a_refused_delivery_gives_the_receive_back', 'the next message is accepted and the sleeper stays asleep'))
def claim_not_returned():
    "P1b, as on the base: a refused delivery keeps the claim"
    sub(PD, "        let _ = self.restore_claimed_receive_split(claimed);\n", "        let _ = claimed;\n")
@control(('a_message_queued_during_a_refused_delivery_wakes_the_receiver', 'nobody else would wake it'))
def no_wake_on_give_back():
    "the claimant gives the receive back and does not look at the queue"
    sub(PD, "        if self.endpoint_has_work_split_read(endpoint_idx) {\n", "        if endpoint_idx == usize::MAX && self.endpoint_has_work_split_read(endpoint_idx) {\n")
@control(('p3_deadline_after_the_claim', 'the deadline took a receive that a delivery holds'), ('p3_deadline_collected_before_the_claim', 'the deadline took a receive that a delivery holds'))
def deadline_takes_a_claimed_receive():
    "P3a, as on the base: the deadline does not ask for a claim"
    sub(RT, "                if tcb.claimed_recv_generation == Some(work.wait_generation) {\n", "                if tcb.claimed_recv_generation == Some(work.wait_generation) && now == u64::MAX {\n")
@control(('p1_plain', 'Plain Two Meta: the sender'), ('p1_reply', 'reply grant=false Two Meta: the replier'))
def shared_page_refused():
    "P1a, as on the base: a page that a fork shares is no destination"
    sub(PD, "                Round::Private(page) => {\n", "                Round::Private(_) if out.cpu.0 != u8::MAX => {\n                    return Err(ParkedRefusal::BadOutput(0, KernelError::UserMemoryFault));\n                }\n                Round::Private(page) => {\n")
@control(('a_receiver_that_is_not_ready_finds_the_message_on_the_queue', 'assertion `left == right` failed: the sender'))
def not_ready_is_an_error():
    "the sender is told of what the receiver lacks"
    sub(PD, "                    ParkedRefusal::NotReady(_) => Ok(BlockedWaiterDelivery::NotReady),\n", "                    ParkedRefusal::NotReady(e) => Err(e.into()),\n")
@control(('a_cpu_that_did_not_answer_loads_its_root_again', 'first=0 cpu=0'))
def resident_root_trusted():
    "the prerequisite is gone: a CPU that did not answer owes nothing"
    sub(RT, "crate::arch::hal::note_unacknowledged(targets);", "let _ = targets;")
exp, tsv = [], []
for f, tests in CONTROLS:
    f()
    open(f"{out}/{f.__name__}.patch", "wb").write(subprocess.run(["git", "-C", tree, "diff"], capture_output=True, check=True).stdout)
    subprocess.run(["git", "-C", tree, "checkout", "-q", "--", "."], check=True)
    exp.append(f"{f.__name__} {' '.join(t for t, _ in tests)}\n"); tsv += [f"{f.__name__}\t{t}\t{m}\n" for t, m in tests]
open(f"{out}/expected.txt", "w").write("".join(exp)); open(f"{out}/../tools/expected-failures.txt", "w").write("".join(tsv))
print(len(CONTROLS), "controls")
