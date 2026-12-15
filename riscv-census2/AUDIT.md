# RISCV-CENSUS2 — audit of the RISC-V workload census (baseline `abe8963`)

Scope: `scripts/qemu-riscv64-core-smoke.sh` (`riscv64_split_census`,
`riscv64_registration_obligation`, workload derivation), `scripts/riscv64-workload-obligations.py`,
`tests/riscv_split_census.rs`, `scripts/fixtures/riscv-workload/`, `scripts/check-d2-publish-race.py`
(read only: the census does not call it, and it is not changed) and the qual-5 replay helpers on
`wip/vfs-ring1r-evidence` `5c4350e`. This is not a kernel audit.

Route survey (120 archived boots, the census-relevant lines only; `tools/` on this branch). These are
the NR 6 split deliveries by caller role and receiver role:
- perf (78 boots):
  - client→VFS dispatcher 34602; init→dispatcher 57; settle thread→dispatcher 158;
  - lane→ramfs A 321; lane→mount B 17; **dispatcher→ramfs A 27**; **init→mount B 3** (after
    VS1_D_FAIL, the direct witness);
  - parks: 54, every one by a lane.
- fd (14 boots): init, the thread and the fork child→dispatcher (5); lane→ramfs B 1.
- storage (8 boots): **fork child (owner)→blkcache 1**; parks 8, blkcache on the block service's
  endpoint.

Every exit claim in the corpus is code 0. Every NR 12 has its `RISCV_SPLIT_FINALIZE_OK nr=12`.

## Findings

**A. Duplicated accounting and policy**
- A1. Spawn policy lives in two places. The shell's `case "$RISCV_WORKLOAD"` derives the extra NR 29
  count again with its own `rg -c` on `VS1_ABANDON round=exit`, `VS1_D_EXIT` and `VR1_EXIT`, counted
  from *any* task. Python counts only init's. A new workload has to be taught both.
- A2. The shell has four copy-pasted per-workload blocks (fd, life, st1, perf), each with its own
  `nr6/nr12/nr16/nr31` counters, message and Python call.
- A3. `fd()` inlines its own NR 12, NR 16 and exit-record checks, which duplicate `fork_exit()` and
  `exit_records()`. `perf()` has a third NR 12 implementation and a fourth NR 16 implementation.

**B. Totals that hide a wrong task: inconsistent delivery verification**
- B1. perf (75 of the 117 boots) checks only *counts*: `finalized=1` dispatches equal
  IPCCALL_DELIVER_SPLIT_OK lines. None of these is checked: caller, receiver, endpoint, record
  uniqueness, the reply-cap execution of the delivery's own record (index+generation), or
  reply-cap failures.
- B2. storage checks only that NR 6 counts match deliveries. The one delivery (owner child→blkcache)
  is not tied to a caller, receiver or endpoint.
- B3. perf parks: a parker counts as a "VFS thread" if any task logged `VFS_LANE_START tid=X`.
  The lane proof `vfs_lanes()` used by fd is not applied, so a fabricated lane-start marker
  admits it. Parks are not tied to an endpoint or to a distinct record.
- B4. perf exits: the exited clients' and the ring fork child's NR 16 must only match the set of
  `outgoing` tids. Their disposition and kernel exit records are not checked (only the settle
  thread's are). perf's NR 12 is not checked against its finalization.

**C. Topology assumptions**
- C1. fd routes allow lane→backend but not dispatcher→backend. The dispatcher's own call path
  (`control_plane/vfs/service.rs` `call_backend`) is legitimate production behaviour, seen 27
  times in perf. Each workload re-derives the VFS topology (dispatcher, lanes, backend endpoints)
  differently or not at all.
- C2. Hardcoded counts: the core chain's 5 NR 29 and 3 NR 23 (contractual: kept), init `tid=1` in
  the terminal-fault derivation (kept: contractual for that cell).

**D. Ordering and attribution limits (documented, kept)**
- D1. NR 6 dispatch lines carry `cpu` but no tid. Dispatch↔delivery is therefore not one-to-one.
  It is attributed as a count with a prefix condition: the k-th delivery precedes the k-th
  dispatch. That condition holds because each dispatch line follows its own delivery on the same
  CPU, and in-order matching is the most permissive pairing. Cross-CPU print order is never used
  to identify which delivery a dispatch is.
- D2. `DISPATCH_POST_WORK_DONE kind=blocked_waiter_reply_cap result=ok` carries no record identity.
  The "every reply-cap execution finished ok" check is an aggregate (count equality and no
  failure line), not per record.
- D3. The remaining order uses are causal and kept:
  - a lane's creation precedes its delivery;
  - a reply-cap execution follows its delivery;
  - a refusal follows its own task's ordering record;
  - blkcache's park lies inside init's queue step.

**E. Evidence handling and cost**
- E1. `load()` reads the whole log into memory, copies it for `\r` replacement, then splits it
  into a list. Every rule rescans the full list, repeatedly: `kernel()` per prefix, `exit_records()`
  four scans per tid, `fd_deliveries()` six scans. A verbose perf boot is about 30 MB gzip /
  hundreds of MB raw.
- E2. Mixed matching: `kernel()` accepts a record anywhere in a non-USER_LOG line; the DISPATCH,
  IPCCALL and SPAWN_THREAD records must start the line. The candidate keeps each class's baseline
  matching and reports how many records were matched mid-line.
- E3. The truncated final line is dropped in both the shell (`sed '$d'`) and Python (`load`).
  Consistent; kept.

**F. Mixed responsibilities.** Workload-specific exceptions are interleaved with generic
verification inside `fd/life/st1/perf`, so adding a route (qual-4's W_fd lane case) or a thread
(the settle exit) meant editing generic code paths.

Not defects: the refusal control's gating (exact image, well-formed seal, proven injected refusal)
and the mount-witness registration via the unmodified grader are sound and are kept as they are.
