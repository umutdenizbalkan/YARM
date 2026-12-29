#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""Write the one-change negative controls as patches against a clean checkout, and what each must fail.
usage: make_controls.py TREE OUTDIR   (TREE is left clean)"""
import subprocess, sys
tree, out = sys.argv[1:3]
PD, IS, RT, TS, EX = "src/kernel/boot/parked_delivery.rs", "src/kernel/boot/ipc_state.rs", "src/runtime.rs", "src/kernel/boot/thread_state.rs", "src/kernel/boot/exec_state.rs"
def sub(path, a, b, n=1):
    p = f"{tree}/{path}"; s = open(p).read()
    assert s.count(a) == n, (path, s.count(a), a); open(p, "w").write(s.replace(a, b))
CONTROLS = []
def control(*tests):
    def add(f): CONTROLS.append((f, tests)); return f
    return add
@control("legacy_nr2_is_woken")
def inferred_claim():
    "L1, as on the base: a missing saved state means claimed"
    sub(IS, "                && t.claimed_recv_generation == Some(record.wait_generation)\n", "                && t.blocked_recv_state.is_none()\n")
    sub(IS, "                        && t.claimed_recv_generation != Some(r.wait_generation)\n", "                        && t.blocked_recv_state.is_some()\n")
@control("p1_a_refused_delivery_gives_the_receive_back")
def claim_not_returned():
    "P1b, as on the base: a refused delivery keeps the claim"
    sub(PD, "        let _ = self.restore_claimed_receive_split(claimed);\n", "        let _ = claimed;\n")
@control("a_message_queued_during_a_refused_delivery_wakes_the_receiver")
def no_wake_on_give_back():
    "the claimant gives the receive back and does not look at the queue"
    sub(PD, "        if self.endpoint_has_work_split_read(endpoint_idx) {\n", "        if endpoint_idx == usize::MAX && self.endpoint_has_work_split_read(endpoint_idx) {\n")
@control("p3_deadline_after_the_claim", "p3_deadline_collected_before_the_claim")
def deadline_takes_a_claimed_receive():
    "P3a, as on the base: the deadline does not ask for a claim"
    sub(RT, "                if tcb.claimed_recv_generation == Some(work.wait_generation) {\n", "                if tcb.claimed_recv_generation == Some(work.wait_generation) && now == u64::MAX {\n")
@control("p2_fork_during_plain", "p2_fork_during_grant")
def outputs_apart():
    "P2, as on the base: the payload is written after the hold that wrote the metadata"
    sub(PD, "            let written =\n                write_judged_range_locked(vm, memory, to.receiver.asid, out.ranges[0].0, payload);\n", "            let written = Ok::<(), KernelError>(());\n")
    sub(PD, "            Commit::Done(made)\n        })?;\n", "            Commit::Done(made)\n        })?;\n        let at = VirtAddr(out.ranges[0].0 as u64);\n        let _ = self.copy_to_user_split(to.receiver.asid, at, payload);\n")
@control("p1_plain", "p1_reply")
def shared_page_refused():
    "P1a, as on the base: a page that a fork shares is no destination"
    sub(PD, "                Round::Private(page) => {\n", "                Round::Private(_) if out.cpu.0 != u8::MAX => {\n                    return Err(ParkedRefusal::BadOutput(0, KernelError::UserMemoryFault));\n                }\n                Round::Private(page) => {\n")
@control("a_replaced_endpoint_gets_nothing")
def record_not_asked():
    "the output is written whether or not the endpoint still names this receive"
    sub(PD, "                if !to.is_waiting_locked(ipc) {\n", "                if !to.is_waiting_locked(ipc) && out.cpu.0 == u8::MAX {\n")
    sub(PD, '            debug_assert!(removed, "found in this hold");\n', '            let _ = removed;\n')
@control("the_last_slot_is_the_capabilitys")
def no_slot_rule():
    "a private page may take the last slot of the receiver's table"
    sub(PD, "                    && !two_slots_free_locked(capability, cnode)\n", "                    && !two_slots_free_locked(capability, cnode)\n                    && out.cpu.0 == u8::MAX\n")
@control("a_receiver_that_is_not_ready_finds_the_message_on_the_queue")
def unanswered_ignored():
    "a CPU that did not answer is not noticed, before or after the page is there"
    sub(PD, "                        (_, Err(e)) => return Err(ParkedRefusal::NotReady(e)),\n", "                        (CowRecovery::FailedClosedInvalidation { .. }, Err(_)) => {}\n                        (_, Err(e)) => return Err(ParkedRefusal::NotReady(e)),\n")
@control("a_receiver_that_is_not_ready_finds_the_message_on_the_queue")
def not_ready_is_an_error():
    "the sender is told of what the receiver lacks"
    sub(PD, "                    ParkedRefusal::NotReady(_) => Ok(BlockedWaiterDelivery::NotReady),\n", "                    ParkedRefusal::NotReady(e) => Err(e.into()),\n")
@control("a_cpu_that_did_not_answer_loads_its_root_again")
def resident_root_trusted():
    "the prerequisite is gone: a CPU that did not answer owes nothing"
    sub(RT, "crate::arch::hal::note_unacknowledged(targets);", "let _ = targets;")
@control("a_result_older_than_the_park_capture_survives_it")
def live_frame_wins():
    "the park capture takes the result lanes from the live frame"
    sub(EX, "            if !still_receiving || tcb.claimed_recv_generation == Some(tcb.blocked_recv_generation)\n            {\n", "            if !still_receiving && outgoing_tid == u64::MAX {\n")
@control("a_refused_delivery_shows_no_capability")
def capability_first():
    "the capability is made before the output is judged, and taken back"
    sub(PD, "                let Some(page) = page else {\n                    return Round::Commit(commit(ipc, capability, vm, memory, source));\n                };\n",
        "                let Some(page) = page else {\n                    return Round::Commit(commit(ipc, capability, vm, memory, source));\n                };\n                let capability = capability.map(|c| {\n                    if let Some(cnode) = out.slot_in {\n                        let object = CapObject::Reply { index: 9, generation: 9 };\n                        let _ = super::cap_memory_mint_split::install_cnode_slot_locked(\n                            c,\n                            cnode,\n                            Capability::new(object, CapRights::SEND),\n                        );\n                    }\n                    c\n                });\n")
@control("a_read_that_fell_into_the_replacement_is_run_again")
def read_ends_the_thread():
    "the other prerequisite is gone: only a write is run again"
    sub("src/kernel/boot/fault_state.rs", "            FaultAccess::Read => facts.mapping_readable,\n", "            FaultAccess::Read => false,\n")
@control("p3_deadline_before_the_output")
def completed_without_the_deadline():
    "the completed receive keeps its deadline"
    sub(PD, "            tcb.ipc_timeout_deadline = None;\n", "")
@control("p2_fork_during_plain")
def fork_too_late():
    "a test premise: the fork is told to start only after the output; the bytes are right and the case must not count"
    sub("src/kernel/boot/recv_copyout_tests/parked/tests.rs", "    let waited = matches!(first, Some(Says::Waits));\n", "    let waited = matches!(first, Some(Says::Done(_)));\n")
with open(f"{out}/expected.txt", "w") as e:
    for f, tests in CONTROLS:
        f()
        diff = subprocess.run(["git", "-C", tree, "diff"], capture_output=True, text=True, check=True).stdout
        assert diff
        open(f"{out}/{f.__name__}.patch", "w").write(diff)
        subprocess.run(["git", "-C", tree, "checkout", "-q", "--", "."], check=True)
        e.write(f"{f.__name__} {' '.join(tests)}\n"); print(f.__name__, len(diff), "-", f.__doc__)
