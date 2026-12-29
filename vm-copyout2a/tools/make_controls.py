#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""Write the one-change negative controls as patches against a clean checkout, and what each must fail.
usage: make_controls.py TREE OUTDIR   (TREE is left clean)"""
import subprocess, sys
tree, out = sys.argv[1:3]
RC, TESTS = "src/kernel/boot/recv_commit.rs", "src/kernel/boot/recv_copyout_tests/tests.rs"
def sub(path, a, b, n=1):
    p = f"{tree}/{path}"; s = open(p).read()
    assert s.count(a) == n, (path, s.count(a), a); open(p, "w").write(s.replace(a, b))
CONTROLS = []
def control(*tests):
    def add(f): CONTROLS.append((f, tests)); return f
    return add
OWN = "used_slots |= matches!(outcome, CowRecovery::Committed { .. });"
KEEP = "Err(MintRefusal::NoSlot) if self.used_slots => {"
@control("a_full_link_table_ends_the_message_on_the_first_call", "a_copy_that_installed_nothing_keeps_nothing", "the_next_message_is_judged_by_itself")
def as_on_the_base():
    "the whole decision as on the base: any CapabilityFull, after any copy that answered Ok"
    sub(RC, OWN, "used_slots = matches!(outcome, _);")
    sub(RC, KEEP, "Err(MintRefusal::NoSlot | MintRefusal::Mint(KernelError::CapabilityFull))\n                    if self.used_slots =>\n                {")
@control("a_full_link_table_ends_the_message_on_the_first_call")
def links_count_as_slots():
    "only the first half: a full table of links is taken for a missing slot"
    sub(RC, KEEP, "Err(MintRefusal::NoSlot | MintRefusal::Mint(KernelError::CapabilityFull))\n                    if self.used_slots =>\n                {")
@control("a_copy_that_installed_nothing_keeps_nothing", "the_next_message_is_judged_by_itself")
def someone_elses_page_counts():
    "only the second half: a page that another thread made private counts as this call's"
    sub(RC, OWN, "used_slots = matches!(outcome, _);")
@control("a_slot_that_goes_during_the_call", "a_private_page_does_not_take_the_capabilitys_slot")
def own_page_does_not_count():
    "the exception is gone: a message is lost to this call's own private page"
    sub(RC, KEEP, "Err(MintRefusal::NoSlot) if self.used_slots && self.index == usize::MAX => {")
@control("a_full_table_and_a_writable_page_cost_the_message", "a_failed_grant_does_not_strand_the_next_sender")
def always_kept():
    "every missing slot keeps the message"
    sub(RC, KEEP, "Err(MintRefusal::NoSlot) => {")
@control("an_unanswered_invalidation_after_the_page_keeps_the_message_and_the_old_frame")
def second_invalidation_ignored():
    "the caller hears nothing of an unanswered invalidation after the install"
    sub(RC, "                    outcome.for_syscall()?;\n", "                    if !matches!(outcome, CowRecovery::FailedClosedInvalidation { .. }) {\n                        outcome.for_syscall()?;\n                    }\n")
@control("a_fork_after_the_output_is_not_counted_as_contention")
def any_fork_counts():
    "a test premise: every fork that finished is said to have waited"
    sub(TESTS, "    let mut waited = matches!(said, Some(Says::Waits));\n", "    let mut waited = matches!(said, Some(Says::Waits)) || when == Fork::Afterwards;\n")
@control("a_fork_during_the_output_gets_all_or_nothing")
def fork_too_late():
    "a test premise: the fork starts only after the output; the bytes are right and the case must not count"
    sub(TESTS, "            let r = fork_beside(&w, nr, b, Fork::AtByte(cut));\n", "            let _ = Fork::AtByte(cut);\n            let r = fork_beside(&w, nr, b, Fork::Afterwards);\n")
# Five controls of VM-COPYOUT2 whose code or test this pass touches.
RT = "src/runtime.rs"
@control("a_page_that_cannot_be_prepared_costs_no_message")
def failed_copy_takes():
    "a page that cannot be made private costs the message after all"
    sub(RC, "                    outcome.for_syscall()?;\n", "                    if let Err(e) = outcome.for_syscall() {\n                        self.with_ipc_split_mut(|ipc| {\n                            if let Ok(i) = live_endpoint_locked(ipc, to.endpoint, max_endpoints) {\n                                let _ = take_locked(ipc, i);\n                            }\n                        });\n                        return Err(e);\n                    }\n")
@control("a_fork_during_the_output_gets_all_or_nothing")
def split_outputs():
    "R2, as on the base: the payload is written after the hold that wrote the metadata"
    sub(RC, "        if output == Output::Written\n            && write_judged_range_locked(vm, memory, self.to.asid, self.to.payload, payload)\n                .is_err()\n        {", "        if output == Output::Written && payload.is_empty() && self.to.room == usize::MAX {")
    sub(RC, "                Round::Done(received) => return Ok(received),\n", "                Round::Done(received) => {\n                    if let Received::Taken(t) = &received\n                        && t.output == Output::Written\n                    {\n                        let bytes = project_recv_delivery(&t.msg).app_payload;\n                        let at = VirtAddr(to.payload as u64);\n                        let _ = self.copy_to_user_split(to.asid, at, bytes);\n                    }\n                    return Ok(received);\n                }\n")
@control("a_failed_grant_does_not_strand_the_next_sender")
def no_wake_on_failure():
    "D1, as on the base: it is not woken when the capability could not be made"
    sub(RT, "        if let Some(sender) = taken.wake {\n", "        if let Some(sender) = taken.wake\n            && !matches!(taken.output, Output::NoCapability(_))\n        {\n")
@control("a_private_page_does_not_take_the_capabilitys_slot")
def no_slot_rule():
    "a private page may take the last slot"
    sub(RC, "            space.occupied_slots().saturating_add(2) <= space.capacity()\n", "            space.occupied_slots() <= space.capacity()\n")
@control("a_competing_receiver_takes_its_own_message")
def remembers_the_message():
    "the message seen in the first round is delivered, whatever is first by then"
    sub(RC, "        let mut used_slots = false;\n", "        let mut used_slots = false;\n        let mut seen = None;\n")
    sub(RC, "                let transfer = extract_cap_transfer_plan(&msg);\n", "                let msg = *seen.get_or_insert(msg);\n                let transfer = extract_cap_transfer_plan(&msg);\n")
    sub(RC, "        let (msg, wake) = take_locked(ipc, self.index);\n        debug_assert_eq!(msg, self.msg);\n", "        let (_, wake) = take_locked(ipc, self.index);\n        let msg = self.msg;\n")
with open(f"{out}/expected.txt", "w") as e:
    for f, tests in CONTROLS:
        f()
        diff = subprocess.run(["git", "-C", tree, "diff"], capture_output=True, text=True, check=True).stdout
        assert diff
        open(f"{out}/{f.__name__}.patch", "w").write(diff)
        subprocess.run(["git", "-C", tree, "checkout", "-q", "--", "."], check=True)
        e.write(f"{f.__name__} {' '.join(tests)}\n"); print(f.__name__, len(diff), "-", f.__doc__)
