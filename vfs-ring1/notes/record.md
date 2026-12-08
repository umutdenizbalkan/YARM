#### VFS-RING1 (from `ecdc4ed9`; tested candidate `f97d5c88`)

A delegated RAMFS file session (VFS-SESSION1, `doc/VFS.md` §3.7) can carry one submission/
completion queue pair, so an ordinary client keeps many registered-buffer operations in flight and
collects their completions with few IPC notifications. VFS stays on the open and lifecycle path
only. ABI v16, no kernel change. Contract: `doc/VFS.md` §3.8.

Every number is a QEMU measurement (TCG, `-smp 2`, strict) on the guest's `CLOCK_MONOTONIC`. Claims
are labelled *live* (graded from boot logs), *hosted* (`cargo test`) or *source*.

**Commits** (branch `wip/vfs-ring1`, ancestry `ecdc4ed9` → …):

| commit | checkpoint | what |
|---|---|---|
| `26e8010b` | 1/3 | `ring_abi` (layout, opcodes, records); ramfs `session_ring.rs` (binding, acceptance, completion reservation, wake protocol, teardown); `file_ring.rs` (`BufPool`, `Lease`, `RingQueue`, fork guard); hosted server and client+server tests; controls lost-wake, drop-cqe, dup-cqe, bell-per-op |
| `f97d5c88` | 2/3 | live witness (init `vr1_ring.rs`, client `ring_witness.rs`), benchmark, `grade-vfs-ring.py`, `vfs-ring-report.py`, smoke profiles `ring-quiet` / `ring-verbose` and four live controls, RISC-V obligations, §3.8 |
| (this record) | 3/3 | the record |

The `26e8010b` message counts 22 server and 11 client+server tests; the candidate's test list has
21 (`ring_tests`) and 10 (`ring_e2e`).

**Authority.** SESSION1 authenticates each direct RPC through NR 21 on its reply capability; a
queue entry is shared memory and has none. So authority is established once, at
`RING_OP_CREATE` — an NR 6 on the backend's endpoint, authenticated like every direct request — and
pinned in the ring: the creator's `(thread group, incarnation)`, the session's `(id, generation)`,
the control registration's `(reg_id, generation)` and the backend instance (its epoch is in the
header, checked by the client against its grant). Every entry is then re-checked against that
binding before it is executed: session live with the same generation and owner, the operation's
right held, the window a live registration of the SAME owner and never a control area, the range
inside it. Nothing the client writes into the ring changes the binding. The doorbell (NR 1, no
capability) is only a hint: the backend re-reads the ring on every wake, spurious or not.

**Who can write the ring** (source, hosted; live for fork, close, destroy and owner exit):
- *fork:* every writable page is copy-on-write in parent AND child after NR 12, so neither side's
  later writes reach the backend's mapping. `RingQueue` refuses every operation after a fork
  through this runtime (`Forked`); the parent destroys the ring by RPC. Live: the child's raw entry
  and the parent's post-fork submission never reach the backend (`d_accepted=0`), `head0`
  unchanged. Finding **VR1-F1**: SESSION1's registered windows diverge the same way after fork
  (re-register after fork); documented in §3.7/§3.8, not repaired here.
- *close / reclaim / sweep / destroy / poison / control area revoked:* the backend publishes
  `DEAD` with its final `sq_head` and `cq_tail` and a reason, then never reads the ring again.
- *backend replacement:* a new instance knows no ring of its predecessor (`STALE_RING`; hosted).
- *owner exit:* VFS's reclaim closes the session; the ring is torn down with it (live: X's ring,
  4 entries unaccepted, `d_torn_down=1`, `live` 3 → 2).

**Acceptance and backpressure** (VFS.md §3.8; source + hosted + live). Indices are 32-bit
free-running, one writer each (`sq_tail`, `cq_head`: client; `sq_head`, `cq_tail`: backend);
entry bytes then a RELEASE store, ACQUIRE loads on the other side; the backend keeps its own heads
and tails and bounds every word it reads (an impossible value poisons the ring). An entry is
*accepted* when the backend has reserved a completion slot for it, snapshotted it into its own
memory, and advanced `sq_head` past it (RELEASE). Every accepted entry gets exactly one completion.
An entry without completion room stays in the SQ, unaccepted: the backend stops that ring, sets
`cq_space_wanted` and serves other rings. A client can therefore have `entries` unaccepted entries
and `entries` posted completions, never more.

**Wake protocol.** Three Dekker pairs, each "store flag, SeqCst fence, re-read the other side":
backend sleep (`backend_idle` vs `sq_tail`, one doorbell per transition to idle), reverse wake
(`cq_space_wanted` vs `cq_head`) and client sleep (`client_waiting` vs `cq_tail`, a shared futex
keyed on the frame's MemoryObject). Hosted tests interleave each pair at every step; the live
witness pauses the backend at three points where a lost wake would hide, with init publishing
work exactly there.

**Buffer lifetime through completion.** A synchronous transfer borrows `&mut Window` until it
returns; the asynchronous equivalent is an owned `Lease` (exclusive for a READ destination, shared
for a WRITE source) that `RingQueue::submit` takes by value and only the `Completion` returns.
While in flight its range cannot be re-leased for a conflicting use, released, or have its window
unregistered (`take_window` refuses); a dropped lease or queue quarantines its range for good; the
backend snapshots each entry before validation and refuses an overlapping write in one pass
(`CONFLICT`). The ring's own control area is never a data window and cannot be unregistered while
the ring lives (`Busy`).

**Explicit offsets.** Queued I/O must carry `SQE_F_EXPLICIT_OFFSET`; it neither reads nor moves
the session's shared cursor (refused `BAD_ENTRY` otherwise). The synchronous cursor contract of
§3.7 is unchanged.

**Live acceptance** (`ring-quiet` and `ring-verbose`, every boot; grade `VFS_RING_GRADE`, rules
CORE, CONSOLE, PARAMS, SEAL, SETUP, ACCEPT, WAKE, EXACT, BYTES, LIFETIME, FORK, COALESCE, BENCH):
1. *Independent queue makes progress while another's CQ is full and undrained.* A (128 entries,
   8 windows of 16 KiB) completes 128 reads and leaves all 128 completions unreaped, then submits
   128 more that the backend cannot accept (`sq_head=128 cq_tail=128 unaccepted=128
   cq_space_wanted=1`). B (8 entries, its own session) then completes six byte-checked 2048-byte
   reads, a 512-byte write, its read-back and the restore, while A's indices stand still
   (`a_unchanged=1`, the backend stopping on A's full CQ 19 times). A then drains: 256 submitted,
   256 completed, 256 exactly once, 0 duplicate, 0 missing, 0 bad bytes; the backend's counters
   agree (`d_accepted = d_completed = 265` including B's 9).
2. *Forced wake races* (3 repetitions × 3 points): the backend pauses at BEFORE_ARM, AFTER_ARM
   and CQ_BEFORE_ARM and init publishes there; every repetition completes with the backend's
   re-read finding the work (`d_arm_found_work=1`), nothing stranded.
3. *Lifetime:* overlap (in-flight range refused for exclusive and shared re-lease and for
   unregistering; two raw overlapping entries in one pass: the second refused `CONFLICT` (17);
   re-lease allowed after the completion); stale registration (refused `REG`/15 with the
   generation status); dropped queue (destroy by RPC, lease quarantined, window stays
   registered); session closed with 4 entries accepted and 4 unaccepted (the 4 accepted complete
   with correct bytes, the 4 unaccepted come back canceled from the final `sq_head`, `state=DEAD
   reason=CLOSE`); fork; owner exit.
4. *Exactly once over the whole boot:* backend `accepted = completed` (5279 on the x86_64 R1
   boot), 0 refused except the two the lifetime cases provoke, `live=0` at the end.

**Controls** (each fails its predeclared rule on all three ports; other rules each one fails are
listed):

| control | what it breaks | named rule | also fails |
|---|---|---|---|
| `nc-ring-lost-wake` | the backend's arm skips the re-read of each ring (blocks on a stale view) | WAKE | SEAL |
| `nc-ring-drop-cqe` | every 31st accepted entry gets no completion | EXACT | ACCEPT, BENCH, BYTES, SEAL, WAKE |
| `nc-ring-dup-cqe` | every 29th completion is posted twice | EXACT | ACCEPT, SEAL, WAKE |
| `nc-ring-bell-per-op` | the client rings after every entry, whatever `backend_idle` says | COALESCE | SEAL, WAKE (BYTES passes: bytes stay correct) |

Hosted controls: `vfs-ring-nc-lost-wake` fails exactly the two arming tests;
`vfs-ring-nc-drop-cqe` and `vfs-ring-nc-dup-cqe` each fail exactly
`every_accepted_entry_completes_exactly_once_over_many_passes`.

**Benchmark: queue pair against warm registered direct RPC** (live; `ring-quiet`, the two quiet
boots R1 and R3 of each port; `scripts/vfs-ring-report.py` over their `samples.json`). In each boot,
one client process runs every cell twice (2 rounds), ring and RPC back to back, swapping which
goes first each round. Both paths use the same session and the same registered windows, already
used by the acceptance phases that run before the benchmark, so both are warm. They also share
the same bytes, explicit offsets (op i reads offset `(i mod (64 KiB / size)) × size`) and buffer
reuse (op i uses slot `i mod depth`). The ring is one queue pair (SQ = CQ = 128 entries). The
RPC is SESSION1's warm registered direct read (one NR 6 per op). Sizes are 64 B (small), 4 KiB
(the SESSION1 comparison) and 16 KiB (multi-page: four pages, one window each). Depths are 1, 8
and 32 for every size, plus 128 at 64 B: 128 in-flight 4 KiB or 16 KiB ranges would need more
than the 16 registrations a backend allows. Each cell pools 4 runs (2 boots x 2 rounds) of 256
ops: n = 1024 latency samples per path. The raw samples are kept per boot (`samples.json`, every
latency in µs, every run's counts).

| port | bytes | depth | ring ops/s (min-max) | rpc ops/s (min-max) | ring/rpc per round | verdict | ring p50 / p99 µs | rpc p50 / p99 µs | ring IPC/op | ops/doorbell | depth mean (max) | ops/pass |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| x86_64 | 64 | 1 | 843 (788-938) | 953 (784-1105) | 0.85-1.03 | within variation | 1104 / 2558 | 880 / 1763 | 1.000 | 1.0 | 1.0 (1) | 1.0 |
| x86_64 | 64 | 8 | 6668 (6005-6994) | 1059 (984-1086) | 5.68-6.60 | faster | 1170 / 2068 | 867 / 1440 | 0.125 | 8.0 | 4.5 (8) | 8.0 |
| x86_64 | 64 | 32 | 22376 (19545-22869) | 1032 (978-1114) | 19.00-22.39 | faster | 1182 / 2944 | 875 / 1411 | 0.031 | 32.0 | 16.5 (32) | 32.0 |
| x86_64 | 64 | 128 | 23570 (13793-24024) | 1080 (1073-1107) | 12.71-22.35 | faster | 2937 / 14206 | 854 / 1235 | 0.008 | 128.0 | 64.5 (128) | 32.0 |
| x86_64 | 4096 | 1 | 869 (704-908) | 1028 (981-1107) | 0.67-0.91 | **slower (depth-1 regression)** | 1133 / 2351 | 837 / 1630 | 1.000 | 1.0 | 1.0 (1) | 1.0 |
| x86_64 | 4096 | 8 | 5896 (4551-6307) | 1075 (711-1142) | 4.42-8.01 | faster | 1288 / 2820 | 831 / 1899 | 0.125 | 8.0 | 4.5 (8) | 8.0 |
| x86_64 | 4096 | 32 | 12511 (11515-13366) | 1028 (863-1114) | 11.64-13.34 | faster | 2307 / 3273 | 861 / 2064 | 0.031 | 32.0 | 16.5 (32) | 32.0 |
| x86_64 | 16384 | 1 | 861 (832-889) | 1021 (970-1047) | 0.82-0.87 | **slower (depth-1 regression)** | 1150 / 1405 | 857 / 1263 | 1.000 | 1.0 | 1.0 (1) | 1.0 |
| x86_64 | 16384 | 8 | 3632 (2970-3862) | 1002 (694-1063) | 3.14-5.05 | faster | 2193 / 4067 | 857 / 1967 | 0.125 | 8.0 | 4.5 (8) | 8.0 |
| aarch64 | 64 | 1 | 923 (761-984) | 1127 (765-1308) | 0.67-1.23 | within variation | 1027 / 2081 | 675 / 2266 | 1.000 | 1.0 | 1.0 (1) | 1.0 |
| aarch64 | 64 | 8 | 5518 (3839-7403) | 1164 (1022-1306) | 3.67-5.90 | faster | 1156 / 3336 | 649 / 1407 | 0.125 | 8.0 | 4.5 (8) | 8.0 |
| aarch64 | 64 | 32 | 21566 (20820-22186) | 1259 (970-1322) | 16.78-21.47 | faster | 1124 / 3615 | 651 / 1506 | 0.031 | 32.0 | 16.5 (32) | 32.0 |
| aarch64 | 64 | 128 | 18525 (16790-18933) | 1239 (1146-1319) | 13.88-16.33 | faster | 1725 / 12217 | 651 / 1665 | 0.008 | 128.0 | 64.5 (128) | 32.0 |
| aarch64 | 4096 | 1 | 909 (807-962) | 1197 (849-1289) | 0.71-1.03 | within variation | 1048 / 2262 | 670 / 1695 | 1.000 | 1.0 | 1.0 (1) | 1.0 |
| aarch64 | 4096 | 8 | 5878 (5543-6209) | 1211 (929-1280) | 4.78-6.05 | faster | 1258 / 2777 | 660 / 1439 | 0.125 | 8.0 | 4.5 (8) | 8.0 |
| aarch64 | 4096 | 32 | 13223 (10730-13933) | 1246 (1203-1294) | 8.74-10.77 | faster | 2006 / 4965 | 652 / 1248 | 0.031 | 32.0 | 16.5 (32) | 32.0 |
| aarch64 | 16384 | 1 | 834 (607-895) | 1028 (880-1100) | 0.55-1.02 | within variation | 1129 / 2479 | 682 / 1763 | 1.000 | 1.0 | 1.0 (1) | 1.0 |
| aarch64 | 16384 | 8 | 3972 (3525-4202) | 894 (603-1160) | 3.51-6.05 | faster | 1931 / 3188 | 777 / 1892 | 0.125 | 8.0 | 4.5 (8) | 8.0 |
| riscv64 | 64 | 1 | 668 (480-674) | 748 (576-951) | 0.53-1.16 | within variation | 1050 / 8356 | 791 / 7690 | 1.000 | 1.0 | 1.0 (1) | 1.0 |
| riscv64 | 64 | 8 | 4915 (3399-6088) | 1061 (696-1086) | 3.16-7.71 | faster | 1145 / 7328 | 667 / 6523 | 0.125 | 8.0 | 4.5 (8) | 8.0 |
| riscv64 | 64 | 32 | 18019 (14627-21477) | 1006 (512-1069) | 14.65-40.90 | faster | 1175 / 8132 | 697 / 7082 | 0.031 | 32.0 | 16.5 (32) | 32.0 |
| riscv64 | 64 | 128 | 12495 (8035-15391) | 756 (458-1011) | 11.09-25.49 | faster | 7786 / 21098 | 1035 / 7876 | 0.008 | 128.0 | 64.5 (128) | 32.0 |
| riscv64 | 4096 | 1 | 376 (345-794) | 707 (516-1125) | 0.47-0.71 | within variation (every round slower) | 1986 / 8854 | 1018 / 7214 | 1.000 | 1.0 | 1.0 (1) | 1.0 |
| riscv64 | 4096 | 8 | 4424 (2583-5394) | 938 (506-1116) | 3.61-6.25 | faster | 1360 / 8454 | 706 / 6779 | 0.125 | 8.0 | 4.5 (8) | 8.0 |
| riscv64 | 4096 | 32 | 11994 (5755-15443) | 915 (789-1125) | 7.29-16.58 | faster | 2285 / 9304 | 683 / 5887 | 0.031 | 32.0 | 16.5 (32) | 32.0 |
| riscv64 | 16384 | 1 | 712 (638-788) | 977 (497-1034) | 0.66-1.46 | within variation | 1075 / 6661 | 676 / 6970 | 1.000 | 1.0 | 1.0 (1) | 1.0 |
| riscv64 | 16384 | 8 | 3486 (1730-3817) | 663 (437-1053) | 3.63-6.30 | faster | 1999 / 9548 | 1083 / 7843 | 0.125 | 8.0 | 4.5 (8) | 8.0 |

How to read it: ops/s is the median run, with the range over the 4 runs. The verdict is `faster`
or `slower` only when the two paths' run ranges do not overlap; otherwise it is `within
variation`. Useful bytes/s = ops/s × size, every byte checked: for example, x86_64 at 4 KiB is
51.2 MB/s for the ring at depth 32 against 4.2 MB/s for the RPC. Latency is end to end:
submission to handled completion for the ring, the synchronous call for the RPC. A ring op at
depth d therefore includes queueing behind d-1 others, which is why ring p50 does not fall with
depth while throughput rises. "Depth mean (max)" is the client's in-flight count at each
submission. "Ops/pass" is what the backend accepted per pass.

What the numbers show
- With 8 or more in flight the queue pair beats the RPC in every cell on every port: about 3-8x
  at depth 8 and 7-41x at depth 32. IPC calls per completed op fall as 1/depth (0.125, 0.031,
  0.008), and ops per doorbell equal the depth: one doorbell per batch, whatever the size.
- Depth 128 is not faster than depth 32. The backend accepts at most 32 entries per pass
  (`RING_BATCH`, ops/pass = 32.0), so 128 in flight only adds queueing: p99 grows to 12-21 ms.
- **Depth-1 regressions:** x86_64 at 4 KiB (0.67-0.91 of the RPC in every round) and at 16 KiB
  (0.82-0.87). At depth 1 a ring op costs a doorbell, a futex wait and a wake, against one NR 6
  round trip: ring p50 is about 1.0-2.0 ms against 0.67-1.0 ms. The other depth-1 cells are within
  run-to-run variation. RISC-V at 4 KiB was slower in every round (0.47-0.71) but its run ranges
  overlap, so by the rule it is within variation; it is reported here as slower in every round
  all the same.

**Qualification** (candidate `f97d5c88`, base `ecdc4ed9`; every step predeclared with its runner's
sha256 before it ran; nothing rerun in place; every failed step kept with a disposition; evidence
`wip/vfs-ring1-evidence`, `vfs-ring1/evidence/`).

| run | what | outcome |
|---|---|---|
| `qual-1` | scope, fmt, hosted, gates, x86_64 live | every step rc 0 except three hosted crate runs (below) and the three hosted controls (expected to fail). Stopped at W_1b x86_64 by the session's 2-hour tool bound (`STOPPED.DISPOSITION.txt`), not by a step |
| `qual-1r1` | resume from W_1b x86_64, AArch64 and RISC-V live, same runner | every step rc 0 except RISC-V `P2` (sync-verbose) and RISC-V `W_fd` |
| `qual-1x` | user-rt flake: one serial run, 20 parallel at the candidate, 20 at the base | 164 passed in all 41; flake not reproduced; predeclared reading "not shown to be pre-existing" |
| `qual-1z` | Z1: 6 interleaved base/candidate pairs, lane-1 placement (240 s boots); Z2: RISC-V `P2` again (pass criterion) | Z1 not resolved (base CPU1 0/6, candidate 1/6). **Z2 failed** |
| `qual-1f` | RISC-V `W_fd` again (pass criterion) | failed only on the census again (one NR 6 split delivery by init's fd-witness thread to VFS's endpoint): the same pre-existing gap; the RISC-V fd regression is not qualified |

*Hosted* (`qual-1`): fmt; hosted lib 6832 passed; integration 7265 passed (46 binaries); fs_servers
652 passed in each of the default, `perf` and `ring` builds (nogen 2); ipc_abi 229; driver_servers
103 (and 103 with the witness); SESSION1's kernel repairs 35; ring grader self-test 37 cases; the
other grader and checker self-tests; gates G1-G8 rc 0. Failures, each with a disposition:
- control_plane 289 passed, 2 failed (`sup_l5b_*`, `sup_l6b_*`): inherited, the same two fail at the
  base (SESSION1 record).
- user-rt 163 passed, 1 failed (`startup_process_manager_caps_require_both_slots`, lib.rs:3997, left
  `None`). `qual-1x` did not reproduce it (41 runs, 0 failures; base 20 runs, 0). **Open.** From
  source: three tests write the process-global `STARTUP_ARG_SLOTS` without a lock and the harness
  runs them on parallel threads; `startup_initrd_slots_decode_from_slots_15_16` writes slot 1 =
  slot 2 = 0, which is exactly the observed `None`. All three are byte-identical at the base;
  VFS-RING1 adds no test or slot access to the crate. Not shown by a run to be pre-existing.

*Live* (strict, `-smp 2`): every boot listed per port in `qual-1/summary.txt` and
`qual-1r1/summary.txt`: core build and smoke, core identity, `ring-quiet` R1/R3, `ring-verbose`
R2, the four live controls, SESSION1's `sync-quiet` P1 and `sync-verbose` P2, and the storage
(`st1`), lifetime, fd and mount (`1b`) regressions.
- x86_64 and AArch64: every step passed.
- RISC-V: every step passed except two.
  - `W_fd` failed one core-smoke check, the retired-set census (total 25413 against a sum of 25412).
    The extra entry is one NR 6 split delivery by the fd witness's fork child to VFS's endpoint,
    a kernel route the `fd` obligations do not count. The same check failed the same way at
    SESSION1's `qual-3` (b1e2aa3e, two NR 6 split deliveries). Every fd-witness case passed.
    `qual-1f` repeated the step: it failed the same check the same way (total 25152 against a sum of 25151; one NR 6 split delivery, this time by init's fd-witness thread 10010), with every fd-witness case passing again. By its predeclaration the RISC-V fd regression is not qualified at the candidate; the attribution is the pre-existing census gap.
  - `P2` (sync-verbose) failed. `qual-1r1`'s boot hit its 9000 s bound in round 0, with VFS's
    `/ram` lane (tid 10008) homed on CPU1: every request crossed CPUs twice and ran about 3x
    slower. `qual-1z` Z1 could not attribute that placement (the base never placed the lane on
    CPU1 in 6 boots; the candidate did once in 6). **Z2 repeated the step and failed inside its
    bound** (6951 s, lane 1 again on CPU1). Every phase ran to the seal; the three-client phases
    lost 13 calls. Each lost call is an `IPCCALL_QUEUED_SPLIT_REFUSED reason=waiter_ordering
    err=WouldBlock` from the kernel's NR 6 split queued route, which answers WouldBlock to an
    ordinary caller when a waiter appears during publication and is not recv-v2 blocked. The VFS
    client returns that error and does not retry. Effects: 8 errors, 4 failed closes, and in one
    READ client 104 reads at the wrong offset, because the refused reads never advanced the
    session's shared cursor. No stored byte was wrong. `qual-1r1`'s P2 also logged 3 of these
    refusals, all in the phase its bound cut off (addendum). No VFS-RING1 code runs on this path:
    the image has no ring, and the kernel, VFS, its lanes and the client transport are unchanged.
    None of SESSION1's RISC-V sync-verbose boots at hand logs a refusal (5 boots, lane 1 on CPU0
    wherever it got far enough to tell). That makes this finding **VR1-F2**, a pre-existing
    route/client contract gap reached when VFS's `/ram` lane and its clients run on different
    CPUs. It is attributed from the logs and the source; no base boot shows it.
- D2 (`D2_PUBLISH_RACE_CHECK`): verdict ok in every boot that carries the markers
  (46 boot directories in qual-1, qual-1r1, qual-1z and qual-1f; 75 races), with 0 defects and 0 unverified. AArch64 quiet and control images carry no D2
  markers; neither does the interrupted `qual-1` W_1b.
- Both SESSION1 acceptance tests pass in every completed boot on all three ports. The direct
  witness (`DIRECT`) and cross-mount progress (`PROGRESS` held and full) are graded in every
  `sync-*` boot, Z2's included.

**Verdict: NOT QUALIFIED; not delivered to `dev`.** The RISC-V `sync-verbose` P2 step failed twice
(`qual-1r1` and `qual-1z` Z2); by its predeclaration Z2 decides, and it failed. The RISC-V fd regression is not qualified either (`qual-1r1` and `qual-1f`, each failing only the census on one NR 6 split delivery the `fd` obligations do not count).
VFS-RING1 is published on `wip/vfs-ring1` (tested candidate `f97d5c88` plus this record) and
`wip/vfs-ring1-evidence`. `claude/yarm-kernel-unlock-u0-f2zh8p` is not fast-forwarded. What would
unblock it: repair VR1-F2 (the split route parks the call as its comment says, or the client
retries a WouldBlock refusal that the kernel guarantees never reached the server), then a new
predeclared RISC-V `sync-verbose` qualification.

**Findings.**
- **VR1-F1** (above): SESSION1 registered windows diverge after fork; documented, not repaired.
- **VR1-F2**: NR 6 split queued route returns `WouldBlock` under `waiter_ordering` to an ordinary
  call; `vfs_client` surfaces it as an error, and a session's shared cursor then disagrees with
  the client's expected offset. Seen live only on RISC-V with VFS's `/ram` lane on CPU1. Not
  repaired (kernel or runtime contract, outside VFS-RING1).
- `startup_process_manager_caps_require_both_slots` (user-rt, hosted): open, 1 failure in 42
  parallel runs at the candidate; likely mechanism the unlocked global in three tests.
- RISC-V `fd` census gap: the `fd` obligations do not count NR 6 split deliveries (SESSION1
  `qual-3` too).

**Limits.**
- RAMFS only; one ring per session, four per backend; 16 registrations per backend (a ring's
  control area is one); windows of at most 16 KiB, so distinct in-flight exclusive ranges are
  bounded by what a client registers (the benchmark: 8 windows, 128 KiB, depth 128 only at 64 B).
- The backend executes entries synchronously inside a pass and accepts at most 32 per pass (`RING_BATCH`), so
  depth 128 is not faster than depth 32 and its p99 grows.
- Depth 1 costs more than the synchronous RPC (doorbell + futex wait + wake against one NR 6).
- Fork: queues and registered windows do not survive it (VR1-F1); re-create after fork.
- The owner's own release of a registered object between the backend's check and its use is not
  prevented (as in §3.7).
- QEMU TCG only; no CPU pinning; home-CPU placement is decided at a thread's first enqueue.
- VR1-F2 (above): on RISC-V, with VFS's `/ram` lane on the other CPU, ordinary NR 6 calls to VFS
  can be refused with `WouldBlock`; not repaired here, and it blocks delivery.

**Evidence** (`wip/vfs-ring1-evidence`, `vfs-ring1/`): one directory per run (`qual-1`, `qual-1r1`,
`qual-1x`, `qual-1z`, `qual-1f`) with its predeclaration, runner, summary, per-step logs, every
boot's serial log, `samples.json`, grades, features and artifact binding, and a disposition,
addendum or verdict for every failed or investigated step; the dev runs; the runners and tools;
this record; `MANIFEST.sha256` and `OMITTED.sha256`.
