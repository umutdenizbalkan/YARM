#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""Write the one-change negative controls as patches against a clean checkout, and what each must fail.
usage: make_controls.py TREE OUTDIR   (TREE is left clean)"""
import subprocess, sys
tree, out = sys.argv[1:3]
RC, RT = "src/kernel/boot/recv_commit.rs", "src/runtime.rs"
def sub(path, a, b, n=1):
    p = f"{tree}/{path}"; s = open(p).read()
    assert s.count(a) == n, (path, s.count(a), a); open(p, "w").write(s.replace(a, b))
CONTROLS = []
def control(*tests):
    def add(f): CONTROLS.append((f, tests)); return f
    return add
@control("the_first_call_delivers_a_plain_message", "the_child_receives_into_its_own_copy")
def cow_refused_late():
    "R1, as on the base: a page a fork shares is found out only when the message is taken"
    sub(RC, "        if let Some(page) = page {\n", "        if page.is_some() {\n            let output = if self.to.meta.is_some() { Output::BadMeta } else { Output::BadPayload };\n            return self.take(ipc, None, output);\n        }\n        if let Some(page) = page {\n")
@control("a_page_that_cannot_be_prepared_costs_no_message")
def failed_copy_takes():
    "a page that cannot be made private costs the message after all"
    sub(RC, "                    outcome.for_syscall()?;\n", "                    if let Err(e) = outcome.for_syscall() {\n                        self.with_ipc_split_mut(|ipc| {\n                            if let Ok(i) = live_endpoint_locked(ipc, to.endpoint, max_endpoints) {\n                                let _ = take_locked(ipc, i);\n                            }\n                        });\n                        return Err(e);\n                    }\n")
@control("a_fork_during_the_output_gets_all_or_nothing")
def split_outputs():
    "R2, as on the base: the payload is written after the hold that wrote the metadata"
    sub(RC, "        if output == Output::Written\n            && write_judged_range_locked(vm, memory, self.to.asid, self.to.payload, payload)\n                .is_err()\n        {", "        if output == Output::Written && payload.is_empty() && self.to.room == usize::MAX {")
    sub(RC, "                Round::Done(received) => return Ok(received),\n", "                Round::Done(received) => {\n                    if let Received::Taken(t) = &received\n                        && t.output == Output::Written\n                    {\n                        let bytes = project_recv_delivery(&t.msg).app_payload;\n                        let at = VirtAddr(to.payload as u64);\n                        let _ = self.copy_to_user_split(to.asid, at, bytes);\n                    }\n                    return Ok(received);\n                }\n")
@control("a_waiting_sender_goes_on", "a_failed_grant_does_not_strand_the_next_sender")
def no_wake():
    "the sender whose message moved up is not woken"
    sub(RT, "        if let Some(sender) = taken.wake {\n", "        if let Some(sender) = taken.wake.filter(|_| false) {\n")
@control("a_failed_grant_does_not_strand_the_next_sender")
def no_wake_on_failure():
    "D1, as on the base: it is not woken when the capability could not be made"
    sub(RT, "        if let Some(sender) = taken.wake {\n", "        if let Some(sender) = taken.wake\n            && !matches!(taken.output, Output::NoCapability(_))\n        {\n")
@control("a_replaced_endpoint_is_not_read")
def endpoint_by_number():
    "D2, as on the base: the endpoint's generation is not compared in the hold that takes"
    sub(RC, "    if ipc.endpoint_generations[index] != generation {", "    if ipc.endpoint_generations[index] != generation && index == usize::MAX {")
@control("a_private_page_does_not_take_the_capabilitys_slot")
def no_slot_rule():
    "a private page may take the last slot"
    sub(RC, "            space.occupied_slots().saturating_add(2) <= space.capacity()\n", "            space.occupied_slots() <= space.capacity()\n")
@control("a_competing_receiver_takes_its_own_message")
def remembers_the_message():
    "the message seen in the first round is delivered, whatever is first by then"
    sub(RC, "        let mut prepared = false;\n", "        let mut prepared = false;\n        let mut seen = None;\n")
    sub(RC, "                let transfer = extract_cap_transfer_plan(&msg);\n", "                let msg = *seen.get_or_insert(msg);\n                let transfer = extract_cap_transfer_plan(&msg);\n")
    sub(RC, "        let (msg, wake) = take_locked(ipc, self.index);\n        debug_assert_eq!(msg, self.msg);\n", "        let (_, wake) = take_locked(ipc, self.index);\n        let msg = self.msg;\n")
@control("only_real_outputs_are_prepared")
def prepares_the_whole_buffer():
    "pages the message does not reach are copied"
    sub(RC, "        match first_page_to_copy_locked(vm, memory, asid, self.to.payload, len) {\n", "        match first_page_to_copy_locked(vm, memory, asid, self.to.payload, self.to.room) {\n")
@control("bad_arguments_keep_their_answers")
def grant_not_undone():
    "a capability nobody was told about stays"
    sub(RC, "                && matches!(output, Output::BadMeta | Output::Short)\n", "                && matches!(output, Output::BadMeta | Output::Short)\n                && made.cap.0 == u64::MAX\n")
@control("a_refused_call_leaves_no_loose_ends", "the_first_call_delivers_a_grant")
def envelope_kept():
    "the envelope of a taken message stays"
    sub(RC, "        if let Some(transfer) = self.transfer {\n            let to", "        if let Some(transfer) = self.transfer.filter(|_| false) {\n            let to")
@control("the_payload_wins_where_the_outputs_overlap")
def metadata_last():
    "the payload is written first"
    p = f"{tree}/{RC}"; s = open(p).read()
    i = s.index("        let mut output = output;\n        if let Some(meta) = self.to.meta"); j = s.index("        if output == Output::Written\n            && write_judged", i); k = s.index("        self.take(ipc, made, output)\n    }\n", j)
    head = "        let mut output = output;\n"
    open(p, "w").write(s[:i] + head + s[j:k] + s[i + len(head):j] + s[k:])
@control("an_answer_uses_up_the_deadline")
def deadline_kept():
    "an answered NR 5 leaves its deadline for the next wait"
    sub(RT, "            crate::kernel::syscall::RecvQueuedSplitPhaseA::Completed(r) => {\n                consume_preread_deadline(cpu);\n", "            crate::kernel::syscall::RecvQueuedSplitPhaseA::Completed(r) => {\n")
@control("the_first_call_delivers_a_plain_message")
def two_looks_only():
    "a valid destination of more than one shared page is given up"
    sub(RC, "    for _ in 0..RECEIVE_ATTEMPTS {\n", "    for _ in 0..RECEIVE_ATTEMPTS.min(2) {\n")
with open(f"{out}/expected.txt", "w") as e:
    for f, tests in CONTROLS:
        f()
        diff = subprocess.run(["git", "-C", tree, "diff"], capture_output=True, text=True, check=True).stdout
        assert diff
        open(f"{out}/{f.__name__}.patch", "w").write(diff)
        subprocess.run(["git", "-C", tree, "checkout", "-q", "--", "."], check=True)
        e.write(f"{f.__name__} {' '.join(tests)}\n"); print(f.__name__, len(diff), "-", f.__doc__)
