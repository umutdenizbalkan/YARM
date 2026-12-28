"""Write the one-change negative controls as patches against a clean checkout.
usage: make_controls.py TREE OUTDIR   (TREE is left clean)"""
import subprocess, sys
tree, out = sys.argv[1:3]
def sub(path, a, b):
    p = f"{tree}/{path}"; s = open(p).read()
    assert s.count(a) == 1, (path, s.count(a), a); open(p, "w").write(s.replace(a, b))
CS, ML = "src/kernel/boot/cnode_state.rs", "src/kernel/boot/memory_lifecycle_state.rs"
def old_limit():       # the old loss: one collection of 32 distinct objects; any other object is dropped,
    # a further slot of a remembered one still counts
    sub(CS, "        let Some(entry) = self.refs.get_mut(self.len) else {\n            return false;\n",
            "        let Some(entry) = self.refs.get_mut(self.len) else {\n            return true;\n")
def count_once():      # a repeated capability is owed once
    sub(CS, "            entry.1 += 1;\n", "            let _ = &entry.1;\n")
def omit_one():        # each batch leaves one debit out
    sub(CS, "    for &(id, owed) in &batch.refs[..batch.len] {\n",
            "    for &(id, owed) in &batch.refs[..batch.len] {\n        let owed = owed - u32::from(done.released == 0);\n")
def extra_debit():     # an object somebody else still holds loses one more
    sub(CS, "        object.cap_refcount = left;\n        done.released", "        let left = left.saturating_sub(1);\n        object.cap_refcount = left;\n        done.released")
def free_borrowed():   # borrowed backing goes to the allocator
    sub(CS, "            KernelState::release_memory_object_slot_locked(memory, slot);\n",
            "            if let Some(object) = memory.memory_objects[slot].as_mut() {\n"
            "                object.kind = super::MemoryObjectKind::Anonymous;\n            }\n"
            "            KernelState::release_memory_object_slot_locked(memory, slot);\n")
def early_reuse():     # the last capability frees the frames, whatever maps or pins them
    sub(CS, "        if left == 0 && object.map_refcount == 0 && object.pin_refcount == 0 {\n", "        if left == 0 {\n")
def window_ignored():  # a DmaRegion capability is not collected, as on the base
    sub(CS, "        let (CapObject::MemoryObject { id } | CapObject::DmaRegion { id, .. }) = object else {\n            return true;\n",
            "        let CapObject::MemoryObject { id } = object else {\n            return true;\n")
def stale_pair():      # the removal does not check whose space it is
    sub(CS, "        .find(|slot| **slot == Some(record))\n", "        .find(|slot| slot.is_some_and(|r| r.cnode == record.cnode))\n")
def saturate():        # an uncovered debit is taken as far as it goes
    sub(CS, "held.and_then(|held| held.checked_sub(owed))", "held.map(|held| held.saturating_sub(owed))")
def not_the_last():    # any thread's reap takes the space down
    sub("src/kernel/boot/reap_claim.rs", ".any(|tcb| tcb.thread_group_id.0 == pid && tcb.status != TaskStatus::Dead)",
        ".any(|tcb| false && tcb.thread_group_id.0 == pid && tcb.status != TaskStatus::Dead)")
for c in [old_limit, count_once, omit_one, extra_debit, free_borrowed, early_reuse, window_ignored, stale_pair, saturate, not_the_last]:
    c()
    diff = subprocess.run(["git", "-C", tree, "diff"], capture_output=True, text=True, check=True).stdout
    open(f"{out}/{c.__name__}.patch", "w").write(diff)
    subprocess.run(["git", "-C", tree, "checkout", "-q", "--", "."], check=True)
    print(c.__name__, len(diff))
