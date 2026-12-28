#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""Write the one-change negative controls as patches against a clean checkout.
usage: make_controls.py TREE OUTDIR   (TREE is left clean)"""
import subprocess, sys
tree, out = sys.argv[1:3]
def sub(path, a, b, n=1):
    p = f"{tree}/{path}"; s = open(p).read()
    assert s.count(a) == n, (path, s.count(a), a); open(p, "w").write(s.replace(a, b))
RT, CC, FT = "src/runtime.rs", "src/kernel/boot/cow_clone.rs", "src/kernel/syscall/fork_txn.rs"
ORD = "src/kernel/boot/cow_order_tests/tests.rs"
def early_capability():   # F1, as on the base: object and capability exist before the bytes are copied
    sub(RT, "        let new_phys = PhysAddr(new_phys_raw);\n        // From here every failure runs", """        let new_phys = PhysAddr(new_phys_raw);
        let max_objects = self.runtime_capacity_config_split_read().max_memory_objects;
        let Ok(early) = self.with_capability_then_vm_memory_split_mut(|capability, _, memory| {
            crate::kernel::boot::private_page::publish_locked(capability, memory, cnode, new_phys, max_objects)
        }) else {
            drop_source(self);
            return R::RefusedAllocation;
        };
        // From here every failure runs""")
    sub(RT, """        let rollback = |shared: &Self| {
            shared.with_memory_split_mut(|memory| {
                let _ = crate::kernel::boot::kernel_mut(&mut memory.frame_allocator)
                    .free_frame(new_phys.0);
                if source_held""", """        let rollback = |shared: &Self| {
            shared.with_capability_then_vm_memory_split_mut(|capability, _, memory| {
                crate::kernel::boot::private_page::withdraw_locked(capability, memory, cnode, early)
            });
            shared.with_memory_split_mut(|memory| {
                let _ = crate::kernel::boot::kernel_mut(&mut memory.frame_allocator)
                    .free_frame(new_phys.0);
                if source_held""")
    sub(RT, """            let Ok(published) = crate::kernel::boot::private_page::publish_locked(
                capability,
                memory,
                cnode,
                new_phys,
                max_objects,
            ) else {
                return Install::Exhausted;
            };
""", """            let published = early;
            if max_objects == 0 {
                return Install::Exhausted;
            }
""")
def no_source_hold():     # F2, as on the base: nothing but the mapping keeps the page that is read
    sub(RT, "                KS::hold_frame_locked(memory, mapping.phys),\n", "                false,\n")
def hold_too_short():     # F2: the hold is given back before the bytes are read
    sub(RT, "        // (6) The page copy. No lock is held: nothing can reach the destination yet.\n",
            "        drop_source(self);\n        let source_held = false;\n        // (6) The page copy. No lock is held: nothing can reach the destination yet.\n")
def rollback_keeps_source():  # a copy that is not installed never gives its hold back
    sub(RT, "                    .free_frame(new_phys.0);\n                if source_held {", "                    .free_frame(new_phys.0);\n                if source_held && false {")
def refusal_keeps_source():   # an unanswered invalidation before the copy keeps the hold
    sub(RT, "            drop_source(self);\n            return R::RefusedInvalidation;", "            return R::RefusedInvalidation;")
def bare_goes_early():    # a frame without an object is given back before every CPU has answered
    sub(RT, "            let keep = source_held && hold.is_none();\n", "            let keep = false;\n")
def bare_ignores_silence():   # ... although a CPU has not answered
    sub(RT, "        if keep && shootdown_acked {\n", "        if keep {\n")
def no_withdrawal():      # a refused mapping leaves the object and the capability behind
    sub(RT, """                crate::kernel::boot::private_page::withdraw_locked(
                    capability, memory, cnode, published,
                );
""", "")
def cap_gone_fails():     # D1: a capability released before its turn makes the fork fail
    sub(FT, ".is_ok_and(|now| now.iter().all(|(listed, _)| *listed != cap)) => {}", ".is_ok_and(|now| false && now.iter().all(|(listed, _)| *listed != cap)) => {}")
def any_failure_skipped():    # D1: every failed delegation is taken for a released capability
    sub(FT, ".is_ok_and(|now| now.iter().all(|(listed, _)| *listed != cap)) => {}", ".is_ok_and(|now| true || now.iter().all(|(listed, _)| *listed != cap)) => {}")
def whole_run_counts():   # T2: what happened before and after the failing fork counts as overlap
    sub(ORD, "    let during = &did[from.min(to)..to];\n", "    let _ = from.min(to);\n    let during = did;\n")
def no_fence():           # VM-COW-ORDER1, A: a store fault copies without an invalidation
    sub(RT, "        if (fence_writers || pending)\n            && !self", "        if (fence_writers || pending && false)\n            && !self")
def no_stamp():           # VM-COW-ORDER1, A: a second write protection of the page goes unnoticed
    sub(RT, "                || protections != space.write_protections()\n", "                || fence_writers && protections != space.write_protections()\n")
def undo_shared():        # VM-COW-ORDER1, B: a failed fork takes back pages a later one has shared
    sub(CC, "let (later_fork, unfinished) = (forks > token.fork,", "let (later_fork, unfinished) = (false && forks > token.fork,")
def rely_on_pending():    # VM-COW-ORDER1, B: a fork takes an earlier, unfinished protection for done
    sub(CC, "                    if earlier_pending {\n", "                    if earlier_pending && false {\n")
for c in [early_capability, no_source_hold, hold_too_short, rollback_keeps_source, refusal_keeps_source, bare_goes_early, bare_ignores_silence,
          no_withdrawal, cap_gone_fails, any_failure_skipped, whole_run_counts, no_fence, no_stamp, undo_shared, rely_on_pending]:
    c()
    diff = subprocess.run(["git", "-C", tree, "diff"], capture_output=True, text=True, check=True).stdout
    open(f"{out}/{c.__name__}.patch", "w").write(diff)
    subprocess.run(["git", "-C", tree, "checkout", "-q", "--", "."], check=True)
    print(c.__name__, len(diff))
