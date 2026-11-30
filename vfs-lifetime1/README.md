# VFS-LIFETIME1 evidence

Audit finding F08: file-grant capabilities accumulated across initramfs, VFS and PM. This pass
makes each holder give up exactly its own copy, through NR 22 `CapRelinquish` (ABI v15) at fixed
commit points. The recipient still uses the exact grant after the intermediaries release theirs,
and grant slots and live slice objects return to their warm baseline. The stage record is
`doc/KERNEL_UNLOCKING.md`, *VFS-LIFETIME1*, and the contract is `doc/VFS.md` §3.4.

The pass branches from `16644365` (RISCV-STRICT1's record). The branch is `wip/vfs-lifetime1`.

## Commits

| commit | tree | what | run |
|---|---|---|---|
| `9b652a74` | | NR 22, commit points, RISC-V split-Complete drain, reap release, witness, grader, controls, tests, docs | `qual-1`: H1 fmt failed, stopped |
| `07b2ff69` | | rustfmt of the lifetime census tests | `qual-2`: the strict x86_64 lifetime boot failed Phase 3B (the witness's own image-14 loader lines), stopped |
| `c610c2df` | | witness-scoped `WITNESS_ZC_FAIL_EXCLUDE_REGEX` in the x86_64 and AArch64 core smokes; grader INJECTED counts the lines | `qual-3`: the strict x86_64 core boot stopped on a boot with no match, stopped |
| `491af1d5` | | the count tolerates no match | `qual-4`: x86_64 and AArch64 passed; the strict RISC-V lifetime boot failed the D2 check, stopped |
| `9220bb1e` | `32fb97d0` | the D2 checker counts a capability-bearing reply's settle as its commit | `qual-5`: every step, **qualified** |
| `bae150be` | | the stage record (`doc/KERNEL_UNLOCKING.md` only) | `record-commit-tests.txt` |

## Layout

| path | what |
|---|---|
| `scripts/vl1_qual.sh` | the runner (`C=`, `RUN=`, `FROM=`, `ONLY_ARCH=`); its sha256 prefix `a7b9ce9d` is printed in every summary header |
| `scripts/vl1_pack.sh` | how this pack was assembled |
| `tools/ledger_table.py` | tabulates the kernel grant ledger of a boot (NR 29 uses; `--checkpoints` for init's checkpoints) |
| `tools/extract_fixture.py` | how the RISC-V census fixture was extracted |
| `evidence/predeclared.sha` | written before qual-1: the runner and the witness scripts; later candidates are named by commit and tree in each summary header |
| `evidence/baseline/` | `16644365` plus `vl1-baseline-instrumentation.patch` (measurement only; never committed): one SMP2 boot per port, `ledger-table.md` each, `summary.txt` (the first runner was killed by a worker restart, then `run2.sh` resumed it) |
| `evidence/dev/` | development boots, each with `DISPOSITION` (`rv-w1` is the superseded design that halted on RISC-V) |
| `evidence/qual-N/summary.txt` | every step (command, head, porcelain, start, rc, duration, free disk), then the DISPOSITION |
| `evidence/qual-N/<step>.log[.gz]` | one log per step; live steps keep their directory (boot log, core-smoke log and rc, artifact binding, sha256 of the bound images, grader output) |
| `evidence/qual-3/zc-block-test/` | the edited Phase 3B blocks run under `set -euo pipefail` on four logs |
| `evidence/base-control-plane-crate-tests.txt` | the two inherited control-plane failures on a clean `16644365` |
| `evidence/record-commit-tests.txt` | lib and census-guard tests on the record commit |
| `refs_before.txt` | the remote refs before this pass |
| `MANIFEST.sha256`, `OMITTED.sha256` | every file kept (as stored), and those kept out, with hashes |

**Conventions:**
- Files over 1 MB are gzipped (`gzip -9n`).
- Kept out, with their hashes in `OMITTED.sha256`:
  - `boot.norm.log`, which is derived (`tr '\r' '\n'` of `boot.log`);
  - `rootfs-init.bin`, a build output whose hash is in the step's `sha256.txt`;
  - empty runner `*.out` files.

To check this pack, run `sha256sum -c MANIFEST.sha256` from this directory.
