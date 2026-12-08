# VFS-SESSION1 evidence

Evidence for VFS-SESSION1 (`doc/KERNEL_UNLOCKING.md`, section "VFS-SESSION1"): a quiet benchmark
console, VFS cross-mount progress (F12 blocking, F16, F18), and delegated RAMFS file sessions whose
I/O bypasses VFS. Every number is a QEMU measurement (TCG, `-smp 2`, strict) on the guest's
`CLOCK_MONOTONIC`.

Commits (branch `wip/vfs-session1`, from `34522275`, ABI v16): the tested candidate is `67739b1c`;
`ecdc4ed9` adds the record (docs only). The record lists every commit and why.

## Verdict

QUALIFIED on `67739b1c`: qual-3 + qual-3r1 (candidate `b1e2aa3e`), bound to `67739b1c` by qual-3b's
identity check (every image except W_fd rebuilt byte-identical, 41 compares), plus qual-3b (scope,
hosted, W_fd strict on three ports). qual-1 (`97975533`) and qual-2 (`c290b5d6`) are superseded, each
with dispositions.

## Layout

- `evidence/qual-1/`, `qual-2/`, `qual-3/`, `qual-3r1/`, `qual-3b/`: one directory per run with
  `predeclared.txt` (qual-2, qual-3, qual-3b), the runner copy, `summary.txt` (every step, rc,
  duration), one log per step, one directory per live boot, and a `*.DISPOSITION.txt` for every
  failed, interrupted or otherwise noted step (qual-2 `STOPPED.DISPOSITION.txt`; qual-3
  `W_fd_strict_smp2_riscv64`, `W_st1_strict_smp2_x86_64`, `H4_crate_control_plane`; qual-3b
  `RESULT.txt` with the count correction).
- `evidence/report-C1-qual-3.md`: the console comparison (sync quiet P1, P3 vs sync verbose P2, P4 per
  port), `scripts/vfs-perf-report.py` over qual-3's `samples.json`.
- `evidence/report-C2-qual-3.md`: relay vs inline vs registered (amortized and per operation),
  103/104/105/512/4096/8192 bytes, `tools/vs1-direct-report.py` over the quiet boots.
- `evidence/d2-verdicts-qual-3.txt`: the D2 publish-race verdict of every core smoke in qual-3,
  qual-3r1 and qual-3b.
- `evidence/dev/`: dev boots and their runner outputs, each failure with its disposition.
- `scripts/`: the runners (`vs1_qual.sh`, `vs1_qual3b.sh`), the identity check (`vs1_identity.sh`),
  the predeclaration writers, and `vs1_pack.sh` (this pack).
- `tools/`: the C-2 report, dev runners, the diagnostic watchdog patch (dev only, never qualified).
- `notes/`: the record as committed and every commit message.
- `refs_before.txt`: the remote refs before VFS-SESSION1 began.

## Per benchmark boot

`boot.log(.gz)` (serial log), `samples.json` (raw samples per phase, windows, VFS counters,
progress/abandon/direct results, written by `scripts/grade-vfs-perf.py`), `grade-perf.txt`,
`features.txt`, `trace-binary.txt`, `sha256.txt`, `artifact-binding.txt` (kernel and initramfs
hashes and feature lists), `core-smoke.log` and `core-smoke.rc` (the strict core smoke, D2 included;
recorded but not graded for quiet images), `stop.txt`.

## Omitted

`OMITTED.sha256` lists, with hashes, what is not stored: derived `boot.norm.log` files (`tr '\r' '\n'`
of `boot.log`), the x86_64 core smoke's shell xtraces (`smoke.log`, 0.9–7 GB raw) over 20 MB
compressed (including those removed from scratch for disk space during qual-3, hashed first:
`evidence/REMOVED_FOR_SPACE.sha256`), and empty runner outputs. `MANIFEST.sha256` lists every
stored file (`sha256sum -c MANIFEST.sha256`).

## Host activity and interruptions

- qual-2 `P2_verbose_strict_smp2_aarch64`: an evidence-pack dry run ran on the host after that
  boot's QEMU had exited (disposition; result kept).
- qual-3: the session container restarted during x86_64 `W_st1`; the run resumed as qual-3r1 from
  that step, as predeclared.

## Repeating it

Build the candidate and run, strict and interleaved per port,
`scripts/qemu-vfs-perf-smoke.sh <arch> 2 sync-quiet|sync-verbose` (and the controls
`nc-sync-router`, `nc-f16-leak`, `nc-direct-relay`, ...), then
`scripts/vfs-perf-report.py --markdown */samples.json` and `tools/vs1-direct-report.py
P1*/samples.json P3*/samples.json`. Only boots interleaved in one run are compared.
