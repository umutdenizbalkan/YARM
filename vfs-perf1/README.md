# VFS-PERF1 evidence

Evidence for VFS-PERF1 (`doc/KERNEL_UNLOCKING.md`, section "VFS-PERF1"): what an ordinary client
pays to use the resident synchronous VFS, the opt-in VFS request trace (audit finding F12,
logging), and the cross-mount blocking baseline (F12, blocking) for VFS-SESSION1 to repeat.
Every number is a QEMU measurement (TCG, `-smp 2`, strict) on the guest's `CLOCK_MONOTONIC`.

Commits (branch `wip/vfs-perf1`, from `c9355188`):
- `9d31d82f` (A): the benchmark and blocking witness, VFS's request path unchanged (the baseline image).
- `931a71d1` (C): the trace gate; the tested candidate.
- `34522275`: the record (docs only).

## Layout

- `evidence/predeclared.txt`: the workload, sample plan and file hashes, written before any
  qualification or baseline boot.
- `evidence/qual-1/`: the qualifying run on C (73 steps; summary.txt, one log per step, one
  directory per live boot). Benchmark boots `P1_off_*`, `P2_on_*`, `P3_off_*`, `P4_on_*`; controls
  `N_trace_leak_*`, `N_wrong_bytes_*`; regressions `W_st1_*`, `W_life_*`, `W_fd_*`, `W_1b_*`.
- `evidence/base-1/` (void, nothing ran), `evidence/base-2/` (the baseline: A, one boot per port).
- `evidence/sup-1/`: post-hoc x86_64 A/off/on/A back-to-back check of cross-run drift.
- `evidence/record/`: the hosted checks on the record commit.
- `evidence/dev/`: dev boots before qualification.
- Every run directory has `DISPOSITION.txt` (dev boots: `DISPOSITION.txt` in each).
- `evidence/report-qual-1.md`, `report-base-2.md`, `report-all.txt`: `scripts/vfs-perf-report.py`
  over the runs' `samples.json`.
- `scripts/vp1_qual.sh` (the runner: qualification and `MODE=baseline`), `scripts/vp1_sup.sh`,
  `scripts/vp1_pack.sh` (this pack); `tools/`: the fixture extractor, the gate applier used to
  write commit C, the record-table helper, the run waiter.
- `notes/`: the commit messages and the record as committed.

## Per benchmark boot

`boot.log(.gz)`: the serial log. `samples.json`: every raw latency sample (ns) per phase, the
phase windows, VFS's counters, the blocking repetitions (written by `scripts/grade-vfs-perf.py`).
`grade-perf.txt`: the grade. `features.txt`, `trace-binary.txt` (trace format strings in the built
`vfs_server`), `sha256.txt` (boot log, kernel, initramfs), `artifact-binding.txt`, `core-smoke.log`
and `core-smoke.rc` (the strict core smoke, D2 included), `stop.txt`.

## Omitted

`OMITTED.sha256` lists, with hashes, what is not stored: the derived `boot.norm.log` files (`tr
'\r' '\n'` of `boot.log`), the x86_64 core smoke's shell xtrace (`smoke.log`, ~0.9 GB per boot)
where it exceeds 20 MB compressed, and empty runner outputs. `MANIFEST.sha256` lists every stored
file (`sha256sum -c MANIFEST.sha256`).

## Repeating the comparison

On a candidate built with `vfs-perf-witness`, per port, strict and interleaved:
`QEMU_SMOKE_STRICT=1 scripts/qemu-vfs-perf-smoke.sh <arch> 2 off`, then `... on`, again `off`, `on`;
then `scripts/vfs-perf-report.py --markdown <dirs>/samples.json`. Only boots interleaved in one run
are comparable: the same image varied by 25% between consecutive boots (`sup-1`).
