# STORAGE-TRANSPORT1 evidence

Sectors move between a client, `blkcache.srv` and the resident block service through registered
system-RAM buffers. Each buffer is allocated by NR 13 object mode (ABI v16), registered through an
authenticated ticket that binds owner, generation, direction and range, and copied through
blkcache's own staging buffer. Replies are correlated by `(request_id, epoch)`. The pass repairs
F09 (inline read size), F10 (the 130-byte write frame) and F11 (blkcache polled once with deadline
0), and implements F15 (registration and teardown). The device is the existing memory-backed one:
this is memory-backed cross-process transport. Hardware virtio, DMA, VFS direct sessions, rings
and benchmarking are later passes. The stage record is `doc/KERNEL_UNLOCKING.md`,
*STORAGE-TRANSPORT1*.

The pass branches from `bae150be` (VFS-LIFETIME1's record). The branch is
`wip/storage-transport1`.

## Commits

| commit | what | run |
|---|---|---|
| `62e0f83b` | ABI v16 NR 13 object mode, registered transport, F09/F10/F11/F15, F17, witness, grader, controls, tests, docs | `qual-1`: stopped during the x86_64 witness boot (no result); a replay showed the U9-RX4 evaluator accepted unidentified timeout lines |
| `4ace5038` | compact reply-timeout identity; the evaluator refuses unidentified lines | `qual-2`: stopped during the hosted steps; no hosted test injected a failure into object mode after acquisition |
| `580de844` | that failure-injection test | `qual-3`: **failed** at the RISC-V witness (INJECTED: the owner's fixed 200 ms wait raced blkcache) |
| `ded6ad60` | the owner exit is ordered by blkcache's forwarded stamp | `qual-4`: interrupted by a worker restart; `qual-4b` continued it and **failed** at the RISC-V witness on D2 rule U (a raced queued reply with no identity). Verdict retained |
| `e8262f4f` | endpoint-local queue identity (`IPC_EP_ENQ`, `IPC_RECV_QUEUED_DELIVERED`, `IPC_RECV_QUEUED_TAKE_ROLLED_BACK`) and D2 rule Q, as a separate commit | `qual-5`: every step, **qualified** |
| `c9355188` | the stage record (`doc/KERNEL_UNLOCKING.md` only) | `record-commit-tests.txt` |

## Where the queued-reply race was exercised

- **Live, with the queue identity:** once, in `qual-5/N_cache_echo_riscv64` (`boot.log` lines
  67921 and 67965). The owner child (tid 10010) took blkcache's (tid 10004) `REG_BEGIN` reply,
  `q=1/1/2`, after its receive publish unwound. Rule Q matched it to its one enqueue and its one
  `user_plain_v2` delivery, with no rolled-back take: verdict `ok`. The control build changes only
  blkcache's write path. The kernel and the owner-exit step are the witness's own.
- **Live, without the identity:** `qual-4b/W_st1_riscv64`. The verdict stays unverified; the
  identity was never printed and cannot be recovered (`replay/d2q-replay.txt`).
- **Hosted:** `st1_q_raced_queued_replies_carry_their_own_endpoint_identity` (two byte-identical
  queued replies through the real block, publish and unwind phases), and the checker self-tests
  (wrong match, duplicate delivery, rolled-back take, ambiguous evidence).
- No dev boot and no qualification witness boot on `e8262f4f` met it (`qual-5/d2q-scan.txt`).

## Layout

| path | what |
|---|---|
| `scripts/st1_qual.sh` | the runner from `qual-4` on (`C=`, `RUN=`, `FROM=`, `ONLY_ARCH=`); its sha256 prefix is in every summary header |
| `scripts/st1_qual.qual1-3.sh` | the runner `qual-1` to `qual-3` used (`qual-4` added the witness-feature crate step) |
| `scripts/st1_pack.sh` | how this pack was assembled |
| `tools/ledger_table.py` | the witness ledger per checkpoint (anonymous objects, pages, references, mappings, frames, CNode occupancy) |
| `tools/qscan.py` | every D2 race in a boot with its terminal (`queued_message_delivered` is rule Q) and the queue-identity line counts |
| `tools/extract_fixture.py` | how the RISC-V census fixtures were extracted |
| `evidence/predeclared.sha` | the runner and witness scripts, written before each run; candidates are named by commit and tree in each summary header |
| `evidence/qual-N/summary.txt` | every step (command, head, porcelain, start, rc, duration, free disk), then the result and the disposition |
| `evidence/qual-N/<step>.log[.gz]` | one log per step; live steps keep their directory (boot log, core-smoke log and rc, artifact binding, sha256 of the bound images, grader output) |
| `evidence/qual-5/d2q-scan.txt` | `tools/qscan.py` over every `qual-5` boot and the three `dev8` boots |
| `evidence/dev/` | development boots, each with `DISPOSITION.txt` |
| `evidence/replay/` | saved boots through the base and changed D2 checkers and the U9-RX4 evaluator, with its own `README.txt` |
| `evidence/mutation/` | the object-mode rollback, forwarded-stamp and queue-identity mutants |
| `evidence/base-control-plane-crate-tests.txt` | the two inherited control-plane failures on a clean `bae150be` |
| `evidence/fs-servers-flake.txt` | the inherited `yarm-fs-servers` initramfs test race, measured on `bae150be` and the candidate |
| `evidence/record-commit-tests.txt` | hosted tests and the doc gates on the record commit |
| `notes/` | the design note and the commit messages |
| `refs_before.txt` | the remote refs at `qual-1`'s start (dev at `bae150be`; `wip/storage-transport1` already pushed at `62e0f83b`) |
| `MANIFEST.sha256`, `OMITTED.sha256` | every file kept (as stored), and those kept out, with hashes |

**Conventions:**
- Files over 1 MB are gzipped (`gzip -9n`).
- Kept out, with their hashes in `OMITTED.sha256`:
  - `boot.norm.log`, which is derived (`tr '\r' '\n'` of `boot.log`); some were removed from
    scratch for disk space after their hashes were recorded;
  - empty runner `*.out` files.

To check this pack, run `sha256sum -c MANIFEST.sha256` from this directory.
