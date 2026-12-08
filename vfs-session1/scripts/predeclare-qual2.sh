#!/usr/bin/env bash
# Writes vs1-evidence/qual-2/predeclared.txt for candidate C, before any qual-2 step runs.
set -eu
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
C=${C:?candidate}; W=$S/vs1-q; O=$S/vs1-evidence/qual-2
mkdir -p $O
[[ ! -e $O/summary.txt ]] || { echo "qual-2 already started"; exit 1; }
cp $S/vs1-tools/vs1_qual.sh $O/vs1_qual.sh
cp $S/vs1-tools/vs1-direct-report.py $O/vs1-direct-report.py
h() { git -C $W show "$C:$1" | sha256sum | cut -c1-64; }
{
cat <<EOF
VFS-SESSION1 qualification qual-2 — predeclared before any qual-2 step
=====================================================================

Candidate: $(git -C $W rev-parse --short=8 $C) (branch wip/vfs-session1), parent chain from 34522275 (ABI v16).
Supersedes qual-1 (candidate 97975533, stopped after its x86_64 sequence; see qual-1/summary.txt and
its DISPOSITION files). Commits since 97975533 and why:
$(git -C $W log --format='  %h %s' --reverse 97975533..$C)

Runner: vs1_qual.sh sha256 $(sha256sum $O/vs1_qual.sh | cut -c1-64) (copied here). Same steps as qual-1 plus
H5_vs1_kernel_repairs (VS1-K1/K2 named tests) and a 9000 s QEMU bound for RISC-V benchmark and
control boots (a verbose RISC-V image with every witness needs more than 4800 s).
Grader: scripts/grade-vfs-perf.py sha256 $(h scripts/grade-vfs-perf.py)
Smoke: scripts/qemu-vfs-perf-smoke.sh sha256 $(h scripts/qemu-vfs-perf-smoke.sh)
Lifetime grader: scripts/grade-vfs-lifetime-witness.py sha256 $(h scripts/grade-vfs-lifetime-witness.py)
fd grader: scripts/grade-vfs-fd-witness.py sha256 $(h scripts/grade-vfs-fd-witness.py)
RISC-V obligations: scripts/riscv64-workload-obligations.py sha256 $(h scripts/riscv64-workload-obligations.py)
Report: scripts/vfs-perf-report.py sha256 $(h scripts/vfs-perf-report.py) (C-1); vs1-direct-report.py
sha256 $(sha256sum $O/vs1-direct-report.py | cut -c1-64) (C-2, copied here; written during qual-1, before any qual-2 boot).

Benchmark files (sha256 at the candidate):
$(for f in crates/yarm-fs-servers/src/fs/ramfs/perf_witness.rs crates/yarm-fs-servers/src/fs/ramfs/session_witness.rs crates/yarm-control-plane-servers/src/control_plane/init/vfs_perf_witness.rs crates/yarm-control-plane-servers/src/control_plane/init/vs1_direct.rs; do echo "$(h $f)  $f"; done)

Platform
- QEMU TCG, -smp 2, strict (QEMU_SMOKE_STRICT=1), on the session's x86_64 host. Ports: x86_64,
  aarch64, riscv64.
- Clock: the guest's CLOCK_MONOTONIC, read by each client around each operation.
- CPU placement: the kernel's home-CPU placement; nothing pinned. Two CPUs.
- Timing overhead: two clock reads per sample (the CAL phase of each boot).

Order (one step at a time; nothing else runs on the host while a qual-2 step runs)
1. Hosted (as qual-1, plus the VS1-K1/K2 named tests).
2. Per port: default image build and strict core smoke (D2); P1 quiet, P2 verbose, P3 quiet,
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

Controls (each must fail its named rule; nc-sync-router PROGRESS and nothing else)
- nc-sync-router -> PROGRESS; nc-f16-leak -> F16; nc-direct-relay -> DIRECT;
  nc-direct-bytes -> DIRECT; nc-direct-nogen -> D_FAILURES; nc-console-leak -> CONSOLE;
  nc-trace-leak -> TRACE; nc-wrong-bytes -> BYTES.

Dispositions: every failed or aborted step keeps its logs and gets a DISPOSITION.txt; nothing is
rerun in place; a rerun is a new named run.

Live vs hosted vs source: as qual-1 (live = graded from boot logs; hosted = cargo test; source =
guards).

Written $(date -u +%FT%TZ), before any qual-2 step.
EOF
} > $O/predeclared.txt
echo "wrote $O/predeclared.txt"
