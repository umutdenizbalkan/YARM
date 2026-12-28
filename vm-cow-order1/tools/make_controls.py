"""Write the one-change negative controls as patches against a clean checkout.
usage: make_controls.py TREE OUTDIR   (TREE is left clean)"""
import subprocess, sys
tree, out = sys.argv[1:3]
def sub(path, a, b, n=1):
    p = f"{tree}/{path}"; s = open(p).read()
    assert s.count(a) == n, (path, s.count(a), a); open(p, "w").write(s.replace(a, b))
RT, CC, VM, SV = "src/runtime.rs", "src/kernel/boot/cow_clone.rs", "src/kernel/vm.rs", "src/kernel/syscall/vm.rs"
CELL = "crates/yarm-control-plane-servers/src/control_plane/init/vm_shared2_witness.rs"
def no_fence():          # A, as on the base: a store fault copies without an invalidation
    sub(RT, "        if (fence_writers || pending)\n            && !self", "        if (fence_writers || pending && false)\n            && !self")
def no_stamp():          # A, as on the base: a second write protection of the page goes unnoticed
    sub(RT, "protections != Some(space.write_protections())", "(fence_writers && protections != Some(space.write_protections()))")
def undo_shared():       # B, as on the base: a failed fork takes back pages a later one has shared
    sub(CC, "let (later_fork, unfinished) = (forks > token.fork,", "let (later_fork, unfinished) = (false && forks > token.fork,")
def undo_any_frame():    # B, as on the base: whatever is mapped at the address is made writable
    sub(CC, """                && space.resolve(at(p))
                    == Some(Mapping {
                        phys: PhysAddr(run.phys.0 + p as u64 * page_sz),
                        flags: protected,
                    })
                && (unfinished || is_cow_page_locked(memory, token.parent_asid, at(p)))
""", "                && (space.resolve(at(p)).is_some() || protected.write || unfinished)\n")
def rely_on_pending():   # B, as on the base: a fork takes an earlier, unfinished protection for done
    sub(CC, "                    if earlier_pending {\n", "                    if earlier_pending && false {\n")
def always_fence():      # cost: every store fault asks every CPU before its copy
    sub(RT, "        if (fence_writers || pending)\n            && !self", "        if (fence_writers || pending || true)\n            && !self")
def stale_mark():        # as on the base: a page mapped over a hole keeps the mark of the one before
    sub(SV, "        // before: left here, a store would make a read-only page writable (VM-COW-ORDER1).\n        KernelState::clear_cow_page_locked(memory, asid, record.virt);\n",
            "        // before: left here, a store would make a read-only page writable (VM-COW-ORDER1).\n")
def unanswered_is_done():  # a copy goes on although a CPU has not answered
    sub(RT, "            && !self.complete_unmap_shootdown_from_split(facts.cpu, asid, page)\n        {\n            return R::RefusedInvalidation;",
            "            && !self.complete_unmap_shootdown_from_split(facts.cpu, asid, page)\n            && false\n        {\n            return R::RefusedInvalidation;")
def cap_gone_fails():    # a capability a sibling gave up during the fork makes it fail, as on the base
    sub("src/kernel/syscall/fork_txn.rs", ".is_ok_and(|now| now.iter().all(|(listed, _)| *listed != cap)) => {}", ".is_ok_and(|now| false && now.iter().all(|(listed, _)| *listed != cap)) => {}")
def forks_in_turn():     # live only: the sibling waits until init's fork is over, so nothing overlaps
    sub(CELL, "            let t0 = now();\n            // SAFETY: the child runs `child`, which uses no other", "            command(12, 0, 0);\n            ok &= until(|| !fork_is_held());\n            let t0 = now();\n            // SAFETY: the child runs `child`, which uses no other")
for c in [no_fence, no_stamp, undo_shared, undo_any_frame, rely_on_pending, always_fence, stale_mark, unanswered_is_done, cap_gone_fails, forks_in_turn]:
    c()
    diff = subprocess.run(["git", "-C", tree, "diff"], capture_output=True, text=True, check=True).stdout
    open(f"{out}/{c.__name__}.patch", "w").write(diff)
    subprocess.run(["git", "-C", tree, "checkout", "-q", "--", "."], check=True)
    print(c.__name__, len(diff))
