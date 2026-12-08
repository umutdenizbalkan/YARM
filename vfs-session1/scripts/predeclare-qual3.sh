#!/usr/bin/env bash
# Writes vs1-evidence/qual-3/predeclared.txt for candidate C, before any qual-3 step runs.
set -eu
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
C=${C:?candidate}; W=$S/vs1-q; O=$S/vs1-evidence/qual-3
mkdir -p $O
[[ ! -e $O/summary.txt ]] || { echo "qual-3 already started"; exit 1; }
cp $S/vs1-tools/vs1_qual.sh $O/vs1_qual.sh
cp $S/vs1-tools/vs1-direct-report.py $O/vs1-direct-report.py
h() { git -C $W show "$C:$1" | sha256sum | cut -c1-64; }
{
cat <<EOF
VFS-SESSION1 qualification qual-3 — predeclared before any qual-3 step
=====================================================================

Candidate: $(git -C $W rev-parse --short=8 $C) (branch wip/vfs-session1), parent chain from 34522275 (ABI v16).
Supersedes qual-2 (candidate c290b5d6), which ran hosted, x86_64 and AArch64 in full (all OK) and
RISC-V core, P1 and P3 (OK) and P2 verbose (FAILED: the exit round's unscaled 20 ms deadline; see
qual-2/P2_verbose_strict_smp2_riscv64.DISPOSITION.txt), and was stopped during RISC-V P4
(qual-2/STOPPED.DISPOSITION.txt). qual-2 superseded qual-1 (candidate 97975533). Commits since
97975533:
$(git -C $W log --format='  %h %s' --reverse 97975533..$C)
qual-3 reruns every step on the new candidate: no result is carried forward from qual-1 or qual-2.

Runner: vs1_qual.sh sha256 $(sha256sum $O/vs1_qual.sh | cut -c1-64) (copied here). Same steps as qual-2; run with
ARCHS="riscv64 aarch64 x86_64", so the port whose verbose images take longest and failed in qual-2
runs first.
Grader: scripts/grade-vfs-perf.py sha256 $(h scripts/grade-vfs-perf.py)
Smoke: scripts/qemu-vfs-perf-smoke.sh sha256 $(h scripts/qemu-vfs-perf-smoke.sh)
Lifetime grader: scripts/grade-vfs-lifetime-witness.py sha256 $(h scripts/grade-vfs-lifetime-witness.py)
fd grader: scripts/grade-vfs-fd-witness.py sha256 $(h scripts/grade-vfs-fd-witness.py)
RISC-V obligations: scripts/riscv64-workload-obligations.py sha256 $(h scripts/riscv64-workload-obligations.py)
Report: scripts/vfs-perf-report.py sha256 $(h scripts/vfs-perf-report.py) (C-1); vs1-direct-report.py
sha256 $(sha256sum $O/vs1-direct-report.py | cut -c1-64) (C-2, copied here; unchanged since qual-1, written before any qual-2 boot).

Benchmark files (sha256 at the candidate):
$(for f in crates/yarm-fs-servers/src/fs/ramfs/perf_witness.rs crates/yarm-fs-servers/src/fs/ramfs/session_witness.rs crates/yarm-control-plane-servers/src/control_plane/init/vfs_perf_witness.rs crates/yarm-control-plane-servers/src/control_plane/init/vs1_direct.rs; do echo "$(h $f)  $f"; done)

Platform
- QEMU TCG, -smp 2, strict (QEMU_SMOKE_STRICT=1), on the session's x86_64 host. Ports: x86_64,
  aarch64, riscv64.
- Clock: the guest's CLOCK_MONOTONIC, read by each client around each operation.
- CPU placement: the kernel's home-CPU placement; nothing pinned. Two CPUs.
- Timing overhead: two clock reads per sample (the CAL phase of each boot).

Order (one step at a time; nothing else runs on the host while a qual-3 step runs: no builds, no
packing, no other boots; only reading logs)
1. Hosted (as qual-1, plus the VS1-K1/K2 named tests).
2. Per port, in the order riscv64, aarch64, x86_64: default image build and strict core smoke (D2); P1 quiet, P2 verbose, P3 quiet,
   P4 verbose (interleaved); controls nc-sync-router, nc-f16-leak, nc-direct-relay; x86_64 only:
   nc-direct-bytes, nc-direct-nogen, nc-console-leak, nc-trace-leak, nc-wrong-bytes; regressions
   W_st1, W_life, W_fd, W_1b.

Paired comparisons (as qual-1)
- C-1 console: sync verbose (P2, P4) vs sync quiet (P1, P3), per kind (STATX, OPEN+CLOSE, READ 4 KiB):
  p50/p99, ops/s, bytes/s; ranges over the two boots of each mode; sample counts
  (vfs-perf-report.py over P1-P4 samples.json).
- C-2 path, quiet boots (P1, P3): the SWEEP, relay through VFS vs direct inline vs registered
  (amortized) vs registered (per operation), 103/104/105/512/4096/8192 bytes, 32 iterations each;
  ops/s pooled over the boots' windows, p50/p99 per-boot ranges, requests/payload/copies/maps per op
  (vs1-direct-report.py); OPEN, registration, warm I/O and teardown accounted separately.

Pass criteria
- Each benchmark boot: VFS_PERF_GRADE result=ok (every rule of the grader above, REFUSED included);
  a verbose image's core smoke strict pass with D2 (a quiet image's core rc is recorded, not graded).
- In a verbose image the progress/abandon/direct witness bounds are stretched ×8 (time_scale=8);
  the acceptance claims rest on the quiet images (time_scale=1).
- Core smokes, regressions: their own strict pass.

Controls (each must fail its named rule; nc-sync-router PROGRESS and nothing else; other rules a
control fails are reported. Observed in qual-2: nc-direct-relay also fails D_SEMANTICS (the relayed
semantic operations) on x86_64 and AArch64)
- nc-sync-router -> PROGRESS; nc-f16-leak -> F16; nc-direct-relay -> DIRECT;
  nc-direct-bytes -> DIRECT; nc-direct-nogen -> D_FAILURES; nc-console-leak -> CONSOLE;
  nc-trace-leak -> TRACE; nc-wrong-bytes -> BYTES.

Dispositions: every failed or aborted step keeps its logs and gets a DISPOSITION.txt; nothing is
rerun in place; a rerun is a new named run.

Live vs hosted vs source: as qual-1 (live = graded from boot logs; hosted = cargo test; source =
guards).

Interruptions: a step cut short by a container restart gets a DISPOSITION and is rerun, with every
later step, in a new named run directory (qual-3r1, qual-3r2, ...) with the same runner, candidate,
ARCHS and FROM=<that step>; steps already finished in qual-3 are not rerun.

Written $(date -u +%FT%TZ), before any qual-3 step.
EOF
} > $O/predeclared.txt
echo "wrote $O/predeclared.txt"
