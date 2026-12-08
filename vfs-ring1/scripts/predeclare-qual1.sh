#!/usr/bin/env bash
# Writes vr1-evidence/$RUN/predeclared.txt for candidate C, before any step of the run.
set -eu
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
C=${C:?candidate}; RUN=${RUN:-qual-1}; W=$S/vr1-q; O=$S/vr1-evidence/$RUN
mkdir -p $O
[[ ! -e $O/summary.txt ]] || { echo "$RUN already started"; exit 1; }
cp $S/vr1-tools/vr1_qual.sh $O/vr1_qual.sh
h() { git -C $W show "$C:$1" | sha256sum | cut -c1-64; }
{
cat <<EOF
VFS-RING1 qualification $RUN — predeclared before any $RUN step
================================================================

Candidate: $(git -C $W rev-parse --short=8 $C) (branch wip/vfs-ring1), parent chain from ecdc4ed9 (ABI v16).
Commits since ecdc4ed9:
$(git -C $W log --format='  %h %s' --reverse ecdc4ed9..$C)

Runner: vr1_qual.sh sha256 $(sha256sum $O/vr1_qual.sh | cut -c1-64) (copied here), ARCHS="${ARCHS:-x86_64 aarch64 riscv64}".
Ring grader: scripts/grade-vfs-ring.py sha256 $(h scripts/grade-vfs-ring.py)
Ring report: scripts/vfs-ring-report.py sha256 $(h scripts/vfs-ring-report.py)
Perf grader (SESSION1 acceptance): scripts/grade-vfs-perf.py sha256 $(h scripts/grade-vfs-perf.py)
Smoke: scripts/qemu-vfs-perf-smoke.sh sha256 $(h scripts/qemu-vfs-perf-smoke.sh)
RISC-V obligations: scripts/riscv64-workload-obligations.py sha256 $(h scripts/riscv64-workload-obligations.py)
D2 checker: scripts/check-d2-publish-race.py sha256 $(h scripts/check-d2-publish-race.py)

Witness and benchmark files (sha256 at the candidate):
$(for f in crates/yarm-ipc-abi/src/ring_abi.rs crates/yarm-fs-servers/src/fs/ramfs/session_ring.rs crates/yarm-user-rt/src/file_ring.rs crates/yarm-fs-servers/src/fs/ramfs/ring_witness.rs crates/yarm-control-plane-servers/src/control_plane/init/vr1_ring.rs; do echo "$(h $f)  $f"; done)

Platform
- QEMU TCG, -smp 2, strict (QEMU_SMOKE_STRICT=1), on the session's x86_64 host.
- Clock: the guest's CLOCK_MONOTONIC (NR 18). Nothing pinned; home-CPU placement; two CPUs.

Order (one step at a time; nothing else runs on the host while a step runs: no builds, no packing,
no other boots; only reading logs)
1. Hosted: scope, fmt, workspace --lib and --tests, the crates (fs-servers with and without the
   ring witness features), the three hosted ring controls (each expected to fail exactly the
   tests named below), feature checks, graders' self-tests, source gates.
2. Per port (x86_64, aarch64, riscv64): default image + strict core smoke (D2, census);
   R1 ring-quiet, R2 ring-verbose, R3 ring-quiet; controls nc-ring-lost-wake, nc-ring-drop-cqe,
   nc-ring-dup-cqe, nc-ring-bell-per-op; SESSION1 acceptance P1 sync-quiet, P2 sync-verbose;
   regressions W_st1 (storage), W_life (lifetime), W_fd (fd), W_1b (mount).

Workload (fixed; ring_witness.rs and vr1_ring.rs)
- Acceptance: A = 128-entry ring, 8 data windows of 16 KiB; B = 8-entry ring, 1 window. A completes
  128 64-byte reads and leaves its CQ full, then submits 128 more; B: 6 reads of 2048 B, a 512-byte
  write, its read-back and restore, byte-checked; then A drains: 256 exactly once.
- Races: 3 x each of RACE_BEFORE_ARM, RACE_AFTER_ARM, RACE_CQ_BEFORE_ARM.
- Lifetime: overlap/conflict, stale registration, dropped queue, close with entries unaccepted,
  fork, owner exit.
- Benchmark (quiet images): READ, explicit offsets, 2 rounds; cells (size x depth, where
  size x depth <= 128 KiB): 64 B x {1, 8, 32, 128}, 4096 B x {1, 8, 32}, 16384 B x {1, 8}; each cell
  one ring run and one warm registered direct RPC run (DirectFile::read_window on the same window
  ranges, file offsets and bytes), order RPC-then-ring in round 0 and ring-then-RPC in round 1;
  256 ops per run, every byte checked, every latency sample dumped (VR1_S). Instrumented images: 1
  round of 32 ops (structure only, no measurement claim).

Comparison (predeclared; vfs-ring-report.py over R1 and R3 of each port)
- Per port, size, depth, path: ops/s (median run, min-max over the 4 runs), useful bytes/s, p50/p99
  latency over all pooled samples with n, IPC calls per completed op, ops per doorbell, in-flight
  depth at submission (mean, max), backend entries per accepting pass, client futex waits per op.
- Ring vs RPC per cell: ratio per interleaved round (min-max); "faster" / "slower" only when the
  runs' ranges do not overlap, else "within run-to-run variation". Depth 1 is reported separately;
  ring slower than RPC at depth 1 is reported as a depth-1 regression.

Pass criteria
- Each ring boot: VFS_RING_GRADE result=ok (every rule; quiet images: BENCH and COALESCE included);
  ring-verbose also its core smoke (strict, D2). Each sync boot: VFS_PERF_GRADE result=ok
  (PROGRESS, DIRECT and every other rule); sync-verbose also its core smoke.
- Core smokes and regressions: their own strict pass.
- D2 over every boot whose image keeps the kernel's markers: verdict=ok.

Controls (each must fail its named rule; other rules a control fails are reported)
- Live: nc-ring-lost-wake -> WAKE; nc-ring-drop-cqe -> EXACT; nc-ring-dup-cqe -> EXACT;
  nc-ring-bell-per-op -> COALESCE (bytes stay correct: BYTES must pass).
- Hosted: vfs-ring-nc-lost-wake fails exactly arming_rereads_so_a_publish_before_or_after_the_arm_is_never_lost
  and arming_on_a_full_cq_rereads_the_head; vfs-ring-nc-drop-cqe and vfs-ring-nc-dup-cqe each fail
  exactly every_accepted_entry_completes_exactly_once_over_many_passes.

Dispositions: every failed or aborted step keeps its logs and gets a DISPOSITION.txt; nothing is
rerun in place; a rerun is a new named run.
EOF
} > $O/predeclared.txt
sha256sum $O/predeclared.txt
