# VFS-RING1 evidence

Evidence for VFS-RING1 (`doc/KERNEL_UNLOCKING.md`, section "VFS-RING1"; contract `doc/VFS.md`
§3.8): one submission/completion queue pair per delegated RAMFS file session, so a client keeps
many registered-buffer operations in flight and collects their completions with few IPC
notifications. ABI v16, no kernel change. Every number is a QEMU measurement (TCG, `-smp 2`,
strict) on the guest's `CLOCK_MONOTONIC`.

Commits (branch `wip/vfs-ring1`, from `ecdc4ed9`): `26e8010b` (1/3), the tested candidate
`f97d5c88` (2/3), and the record (3/3, docs only).

## Verdict

NOT QUALIFIED; not delivered to `dev`. The RISC-V `sync-verbose` P2 step (SESSION1's benchmark on
the candidate's image, with no ring present) failed twice: `qual-1r1` hit its time bound, and
`qual-1z` Z2, the predeclared deciding run, failed inside its bound. Z2 lost 13 client calls to the
kernel's NR 6 split route, which answered `WouldBlock` (`waiter_ordering`); this is finding VR1-F2
(`evidence/qual-1z/Z2_DISPOSITION.txt`). The RISC-V fd regression (W_fd) also failed twice, `qual-1r1` and `qual-1f`, each only on the core smoke's census: one NR 6 split delivery that the `fd` obligations do not count, a gap SESSION1's `qual-3` hit too. It is not qualified either.
Every other live step on x86_64, AArch64 and RISC-V passed, and so did every ring acceptance rule
and control.

## Layout

- `evidence/qual-1/`, `qual-1r1/`, `qual-1x/`, `qual-1z/`, `qual-1f/`: one directory per run, each
  with its `predeclared.txt` (qual-1 also keeps `predeclared.malformed-backticks.txt`, its
  first rendering), runner copy,
  `summary.txt` (every step, rc and duration), one log per step, one directory per live boot, and a
  `*.DISPOSITION.txt`, `*.ADDENDUM.txt` or `VERDICT.txt` for every failed, interrupted or
  investigated step:
  - qual-1: `STOPPED.DISPOSITION.txt` (the session's tool bound, not a step),
    `H4_crate_user_rt.DISPOSITION.txt`, `H4_crate_control_plane.DISPOSITION.txt` and
    `HOST_ACTIONS.txt`;
  - qual-1r1: `RESUMED_FROM_qual-1.txt`, `HOST_ACTIONS.txt`,
    `P2_verbose_strict_smp2_riscv64.DISPOSITION.txt` and `.ADDENDUM.txt`, and
    `W_fd_strict_smp2_riscv64.DISPOSITION.txt`;
  - qual-1x: `VERDICT.txt`;
  - qual-1z: `Z1_VERDICT.txt`, `Z2_DISPOSITION.txt` and `lane_home.py`;
  - qual-1f: `VERDICT.txt`.
- `evidence/dev/`: the dev boots with their runner outputs and dispositions.
- `scripts/`: the runners (`vr1_qual.sh`, `vr1_qual1x.sh`, `vr1_qual1z.sh`, the qual-1f runner in
  `evidence/qual-1f/`), the chains, the predeclaration writer, `lane_home.py`, the dev runner, and
  `vr1_pack.sh` (this pack).
- `notes/`: the record as committed.
- `refs_before.txt`: the remote refs before VFS-RING1 began.

## Per live boot

`boot.log(.gz)` (serial log), `samples.json` (ring and RPC latency samples in µs and every run's
counts for the ring profiles; SESSION1's per-phase samples for the `sync-*` profiles),
`grade-ring.txt` or `grade-perf.txt`, `features.txt`, `trace-binary.txt`, `sha256.txt`,
`artifact-binding.txt` (kernel and initramfs hashes and feature lists), `core-smoke.log` and
`core-smoke.rc` (the strict core smoke, D2 included; recorded but not graded for quiet images),
`stop.txt`. The benchmark table in the record is `scripts/vfs-ring-report.py` (in the candidate)
over the R1 and R3 `samples.json` of each port.

## Omitted

`OMITTED.sha256` lists, with hashes, what is not stored: derived `boot.norm.log` files, the
x86_64 core smoke's shell xtraces over 20 MB, and empty runner outputs. `MANIFEST.sha256` lists
every stored file (`sha256sum -c MANIFEST.sha256`).

## Host activity and interruptions

- qual-1 stopped at W_1b x86_64 because of the session's 2-hour bound on tool commands; it was
  resumed as qual-1r1 from that step with the same runner, detached from the bound.
- `evidence/qual-1/HOST_ACTIONS.txt`: a dev build cache freed between two steps (no step running).
- `evidence/qual-1r1/HOST_ACTIONS.txt`: a breach of the quiet-host rule. Two `cargo test --list`
  runs in the dev worktree compiled a test binary for about 9 s while RISC-V P2 booted. The step
  is kept and graded as run.
