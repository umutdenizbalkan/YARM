"""Write the one-change negative controls as patches against a clean checkout.
usage: make_controls.py TREE OUTDIR   (TREE is left clean)"""
import subprocess, sys
tree, out = sys.argv[1:3]
def sub(path, a, b):
    p = f"{tree}/{path}"; s = open(p).read()
    assert s.count(a) == 1, (path, s.count(a), a); open(p, "w").write(s.replace(a, b))
FE, CC = "src/kernel/boot/fork_exclusion.rs", "src/kernel/boot/cow_clone.rs"
EXCL = "    let page_sz = PAGE_SIZE as u64;\n    for run in runs.ordinary {\n"
def child_maps():      # the child also gets the parent's excluded pages, with the parent's rights
    sub(FE, "    pub(crate) ordinary: alloc::vec::Vec<ParentRun>,\n",
        "    pub(crate) ordinary: alloc::vec::Vec<ParentRun>,\n    pub(crate) excluded: alloc::vec::Vec<ParentRun>,\n")
    sub(FE, "        ordinary: alloc::vec::Vec::new(),\n", "        ordinary: alloc::vec::Vec::new(),\n        excluded: alloc::vec::Vec::new(),\n")
    sub(FE, "                runs.excluded_runs += 1;\n", "                runs.excluded.push(ParentRun { virt, mapping, pages });\n                runs.excluded_runs += 1;\n")
    sub(CC, EXCL, "    for run in &runs.excluded {\n        for p in 0..run.pages as u64 {\n            let at = p * PAGE_SIZE as u64;\n"
        "            let _ = super::vm_image_locked::map_user_page_in_asid_raw_locked(\n                vm, memory, child_asid, VirtAddr(run.virt.0 + at),\n"
        "                Mapping { phys: PhysAddr(run.mapping.phys.0 + at), flags: run.mapping.flags },\n"
        "                super::vm_image_locked::DisplacementContract::Fresh,\n            );\n        }\n    }\n" + EXCL)
def child_cap():       # a fork's inheritance no longer asks whether an object is excluded
    sub("src/kernel/boot/fork_owners.rs", "        !KernelState::capability_names_excluded_memory_locked(memory, *object)\n",
        "        let _ = (memory, object);\n        true\n")
    sub("src/kernel/boot/memory_lifecycle_state.rs", "        if fork_inheritance && Self::", "        if false && fork_inheritance && Self::")
def write_protect():   # the parent's excluded DATA pages are write-protected and marked like any other.
    # The one-page ring is spared, or the witness could not report; and the preflight's own refusal
    # of a marked excluded page is off, or it would stop the second fork and hide the damage.
    sub(FE, "                    if !owned || super::cow_clone::is_cow_page_locked(memory, asid, va) {\n",
        "                    if !owned || false && super::cow_clone::is_cow_page_locked(memory, asid, va) {\n")
    sub(FE, "    pub(crate) ordinary: alloc::vec::Vec<ParentRun>,\n",
        "    pub(crate) ordinary: alloc::vec::Vec<ParentRun>,\n    pub(crate) excluded: alloc::vec::Vec<ParentRun>,\n")
    sub(FE, "        ordinary: alloc::vec::Vec::new(),\n", "        ordinary: alloc::vec::Vec::new(),\n        excluded: alloc::vec::Vec::new(),\n")
    sub(FE, "                runs.excluded_runs += 1;\n", "                runs.excluded.push(ParentRun { virt, mapping, pages });\n                runs.excluded_runs += 1;\n")
    sub(CC, EXCL, "    for run in runs.excluded.iter().filter(|run| run.mapping.flags.write && run.pages > 1) {\n"
        "        if let Some(Ok(original)) = vm.get_mut(parent_asid).map(|a| a.write_protect_run_head_in_place(run.virt)) {\n"
        "            token.wp.push(CowWpRun { virt: run.virt, original, pages: run.pages });\n"
        "            token.shootdown.runs.push(CowRun { virt: run.virt, pages: run.pages });\n"
        "            for p in 0..run.pages as u64 {\n                let _ = mark_cow_page_locked(memory, parent_asid, VirtAddr(run.virt.0 + p * PAGE_SIZE as u64));\n"
        "            }\n        }\n    }\n" + EXCL)
def no_queue_check():  # a fork never looks at the pending transfers
    sub(FE, "    if memory.excluded_objects == 0 || receivable.is_empty() {\n", "    if true || memory.excluded_objects == 0 || receivable.is_empty() {\n")
def bare_cap():        # only a transfer that describes a region counts
    sub(FE, "            let object = envelope.source_object;\n", "            envelope.shared_region?;\n            let object = envelope.source_object;\n")
def run_head():        # runs merge whatever their policy, and a run's head decides for all of it
    sub("src/kernel/vm.rs", "            || prev.policy != policy\n", "")
    sub("src/kernel/vm.rs", "            && next.policy == policy\n", "")
    sub(FE, "                if let Some(&(owned, _)) = extents.iter().find(|&&(s, e)| s < end && start < e) {\n",
        "                if let Some(&(owned, _)) = extents.iter().find(|&&(s, e)| false && s < end && start < e) {\n")
def decode():          # the typed fork() reads only the error lane, as before the fix
    sub("crates/yarm-user-rt/src/lib.rs", "        if error != 0 || (ret0 != 0 && ret0 < FORK_CHILD_TID_MIN) {\n", "        if error != 0 {\n")
def early_check():     # the queue is checked in a section of its own, before the publication's
    gap = "            Ok::<(), ForkPublishRefusal>(())\n        })?;\n"
    sub("src/runtime.rs", """                return Err(ForkPublishRefusal::PendingTransfer(pending));
            }
""", """                return Err(ForkPublishRefusal::PendingTransfer(pending));
            }
""" + gap + """        self.with_task_then_ipc_then_memory_split_mut(|tcbs, _ipc, _memory| {
""")
    sub("src/kernel/boot/fork_owners.rs", """        let result = self.with_task_then_ipc_then_memory_mut(|tcbs, ipc, memory| {
""", """        self.with_task_then_ipc_then_memory_mut(|tcbs, ipc, memory| {
""")
    sub("src/kernel/boot/fork_owners.rs", """                return Err(ForkPublishRefusal::PendingTransfer(pending));
            }
""", """                return Err(ForkPublishRefusal::PendingTransfer(pending));
            }
""" + gap + """        let result = self.with_task_then_ipc_then_memory_mut(|tcbs, _ipc, _memory| {
""")
def unacked_release(): # NR 4 settles a page although its invalidation was not acknowledged
    sub("src/runtime.rs", """                let shootdown_ok =
                    self.complete_unmap_shootdown_from_split(requester, asid, VirtAddr(va as u64));
""", """                let _ =
                    self.complete_unmap_shootdown_from_split(requester, asid, VirtAddr(va as u64));
                let shootdown_ok = true;
""")
for c in (child_maps, child_cap, write_protect, no_queue_check, bare_cap, run_head, decode, early_check, unacked_release):
    c()
    d = subprocess.run(["git", "-C", tree, "diff"], capture_output=True, text=True, check=True).stdout
    open(f"{out}/{c.__name__}.patch", "w").write(d); print(c.__name__, d.count("\n+") - d.count("\n+++"), "added")
    subprocess.run(["git", "-C", tree, "checkout", "-q", "--", "."], check=True)
