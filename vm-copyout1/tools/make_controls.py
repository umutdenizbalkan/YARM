"""Write the one-change negative controls as patches against a clean checkout.
usage: make_controls.py TREE OUTDIR   (TREE is left clean)"""
import subprocess, sys
tree, out = sys.argv[1:3]
def sub(path, a, b):
    p = f"{tree}/{path}"; s = open(p).read()
    assert s.count(a) == 1, (path, s.count(a), a); open(p, "w").write(s.replace(a, b))
VL, UM, RT = "src/kernel/boot/vm_image_locked.rs", "src/kernel/boot/user_memory_state.rs", "src/runtime.rs"
FS, CELL = "src/kernel/boot/fault_state.rs", "crates/yarm-control-plane-servers/src/control_plane/init/vm_shared2_witness.rs"
def old_refusal():     # copy-on-write memory is refused, as on the base
    sub(VL, "        Ok(PageForWrite::NeedsPrivateCopy)\n", "        Err(refusal)\n")
def first_page_only(): # the second page is not judged before the first byte is written
    sub(VL, "    let mut shared = None;\n    super::user_memory_state::walk_user_range_by_page(start, bytes.len(), |addr| {",
            "    let mut shared = None;\n    super::user_memory_state::walk_user_range_by_page(start, 1, |addr| {")
def shared_frame():    # the answer goes into the frame the fork shares; no copy is made
    sub(VL, "        Ok(PageForWrite::NeedsPrivateCopy)\n",
            "        let mapping = space.resolve(page).ok_or(refusal)?;\n        Ok(PageForWrite::Writable(mapping.phys))\n")
def two_holds():       # each half of the answer has a hold of its own
    sub(UM, """            let shared = self.with_vm_then_memory_split_mut(|vm, memory| {
                super::vm_image_locked::write_user_all_or_nothing_locked(
                    vm, memory, asid, va, bytes,
                )
            })?;
""", """            let mut shared = None;
            for (at, half) in [(0, &bytes[..8]), (8, &bytes[8..])] {
                let va = VirtAddr(va.0 + at);
                shared = shared.or(self.with_vm_then_memory_split_mut(|vm, memory| {
                    super::vm_image_locked::write_user_all_or_nothing_locked(vm, memory, asid, va, half)
                })?);
            }
""")
def no_recheck():      # the copy is installed over whatever is there now
    sub(RT, "            if space.resolve(page) != Some(old_mapping)\n", "            if false && space.resolve(page) != Some(old_mapping)\n")
    sub(RT, "                || !crate::kernel::boot::cow_clone::is_cow_page_locked(memory, asid, page)\n", "")
def no_stamp():        # a second write protection of the page goes unnoticed
    sub(RT, "(fence_writers && protections != Some(space.write_protections()))", "(false && protections != Some(space.write_protections()))")
def no_fence():        # the copy does not wait for the other CPUs' writable translations
    sub(RT, "        if fence_writers && !self.complete_unmap_shootdown_from_split(facts.cpu, asid, page) {",
            "        if false && !self.complete_unmap_shootdown_from_split(facts.cpu, asid, page) {")
def overtaken_leak():  # a copy that was overtaken is not given back
    sub(RT, "            Install::Overtaken => {\n                rollback(self);\n", "            Install::Overtaken => {\n")
def early_free():      # the old page is released without the other CPU's answer
    sub(RT, "        let shootdown_acked = self.complete_unmap_shootdown_from_split(facts.cpu, asid, page);\n",
            "        let answered = self.complete_unmap_shootdown_from_split(facts.cpu, asid, page);\n"
            "        if let Some(object_id) = hold.filter(|_| !answered) {\n"
            "            self.with_memory_split_mut(|memory| {\n"
            "                crate::kernel::syscall::vm::settle_displaced_hold_locked(memory, object_id, old_phys)\n            });\n        }\n"
            "        let shootdown_acked = answered;\n")
def stale_mark():      # a mark stays when a read-only page is mapped over a hole, as on the base
    sub(VL, "    // that was mapped read-only. A clone marks its pages after it has mapped them.\n    KernelState::clear_cow_page_locked(memory, asid, virt);\n",
            "    // that was mapped read-only. A clone marks its pages after it has mapped them.\n    if mapping.flags.write {\n        KernelState::clear_cow_page_locked(memory, asid, virt);\n    }\n")
def store_ends_thread():  # a store into a page made writable meanwhile is terminal, as on the base
    sub(FS, "    if matches!(facts.access, FaultAccess::Write) && facts.mapping_present && facts.mapping_writable\n",
            "    if false && matches!(facts.access, FaultAccess::Write) && facts.mapping_present && facts.mapping_writable\n")
def asked_twice():     # live only: the cell makes each call twice
    sub(CELL, "    let (ret0, err) = unsafe { sys::clock_gettime_raw(sys::CLOCK_MONOTONIC, at) };\n",
              "    let _ = unsafe { sys::clock_gettime_raw(sys::CLOCK_MONOTONIC, at) };\n"
              "    // SAFETY: as above.\n    let (ret0, err) = unsafe { sys::clock_gettime_raw(sys::CLOCK_MONOTONIC, at) };\n")
for c in [old_refusal, first_page_only, shared_frame, two_holds, no_recheck, no_stamp, no_fence, overtaken_leak, early_free, stale_mark, store_ends_thread, asked_twice]:
    c()
    diff = subprocess.run(["git", "-C", tree, "diff"], capture_output=True, text=True, check=True).stdout
    open(f"{out}/{c.__name__}.patch", "w").write(diff)
    subprocess.run(["git", "-C", tree, "checkout", "-q", "--", "."], check=True)
    print(c.__name__, len(diff))
