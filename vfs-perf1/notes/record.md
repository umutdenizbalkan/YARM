#### VFS-PERF1 (from `c9355188`; tested candidate `931a71d1`)

What an ordinary client pays to use the resident synchronous VFS, and a baseline VFS-SESSION1 can
repeat. Audit finding F12 has two parts: VFS's routine per-request logging, and VFS waiting for a
backend's reply before it receives the next client request. **Every number below is a QEMU
measurement** (TCG, `-smp 2`, strict), taken on the guest's `CLOCK_MONOTONIC` (NR 18, ns) and never
converted to hardware time. Nothing here is a claim about hardware performance.

**Baseline** (`c9355188`, from source and the saved logs of earlier witness boots):
- **Logging.** `vfs/service.rs` and `vfs/router.rs` log receipt (`VFS_RECV_GOT_MSG`), routing
  (`VFS_ROUTE_LOOKUP`), the backend call (`VFS_FORWARD_CALL`) and its reply (`VFS_BACKEND_REPLY`),
  descriptor open/close/state and grant relay. Each `user_log!` formats its message in VFS and
  enters the kernel through NR 15 (`DebugLog`). The saved fd-witness logs of every port show 4.79
  VFS NR 15 lines per request. Measured live on the pre-gate image (commit `9d31d82f`, VFS
  unchanged from the base): **4.000 NR 15 calls per STATX and 3.034 per 64-byte READ**, counted by
  VFS itself.
- **Blocking.** `KernelRouterIo::call_backend` (`vfs/service.rs`) sends NR 6 to the backend and then
  blocks in `ipc_recv_v2` on VFS's backend reply endpoint. VFS has one thread and receives its next
  client request only after that reply or its failure. A held backend therefore holds every other
  client, whatever mount it uses.

**Mechanism.**
- **The trace gate** (commit `931a71d1`). The routine success-path markers go through `vfs_trace!`
  (`control_plane/vfs/mod.rs`), which is `yarm_user_rt::log_if!(REQUEST_TRACE, …)`, with
  `REQUEST_TRACE = cfg!(feature = "vfs-request-trace")`, default off.
  - `log_if!` puts the `user_log!` inside `if $on { … }`. With a constant `false` the branch is
    dead, so the arguments are not evaluated, nothing is formatted and NR 15 is not entered.
    Hosted tests in `yarm-user-rt` pin both (a disabled trace neither evaluates an argument with a
    side effect nor reaches the formatter).
  - The gated set (11 markers), and what stays always logged (errors, refusals, rejections,
    lifecycle and recovery, mount administration, startup), are in `doc/VFS.md` §3.5. The
    rejected-completion `VFS_GRANT_RELEASE` stays always logged; only a delivered grant's release
    is gated.
  - VFS prints `VFS_REQUEST_TRACE mode=on|off` once at startup.
  - `tests/vfs_perf_scope.rs` checks the source: no routine marker is passed to `user_log!` in
    `service.rs` or `router.rs`; every one is emitted through `vfs_trace!`; no `vfs_trace!` argument
    has an effect (`io.`, `relinquish`, `release(`, `reply_client`, `.take()`, `+= `); no default
    feature list enables the trace.
- **Marker inventory** (who reads the gated markers). The fd witness grader (`VFS_FORWARD_CALL`,
  `VFS_ROUTE_LOOKUP`, `VFS_FD_*`), the mount witness grader and the RISC-V `mount` obligation
  (`VFS_FORWARD_CALL`), and the lifetime witness grader (`VFS_GRANT_*`). Their smokes build
  `vfs-request-trace` in every profile, so their evidence is unchanged; a scope test fails if a
  profile drops it. The three core smokes, the D2 checker, the storage witness and the read-path
  witness read none of them (scope test over the core smokes; the D2 fixtures carry VFS lines only
  as context).
- **The benchmark** (commit `9d31d82f`, default-off `vfs-perf-witness`;
  `scripts/qemu-vfs-perf-smoke.sh`, `scripts/grade-vfs-perf.py`, `scripts/vfs-perf-report.py`).
  - Clients are three separate `ramfs_srv` processes (image 11) in a client role, each with its own
    endpoint. init transfers its VFS SEND capability to each (NR 1 capability transfer). Every
    request goes through the production path: `yarm_user_rt::vfs_client` → VFS → ramfs at `/ram/`
    and back. A second ramfs is mounted at `/ram/b/` (mount B).
  - Each ramfs instance seeds three 9216-byte files, `byte(f, off) = (f·131 + off·7 + (off>>8)·3 +
    0x5A) & 0xFF`. The grader recomputes every digest (FNV-1a 64) from that function.
  - VFS counts, behind the feature: client requests, NR 6 backend calls, backend receives, NR 7
    replies, NR 21 op 0 and op 1 queries, and its own NR 15 calls (user-rt `debug-log-count`).
    init reads them before and after every phase through a counter query that VFS answers before
    anything is counted or logged for it.
  - Nothing is logged inside a timed phase: clients log their raw samples afterwards (`DUMP`), and
    init logs nothing between sending RUN and the last client's answer (scope test).
- **Cross-mount blocking.** Backend A is the ordinary `/ram/` ramfs. A STATX of `/ram/vp1-hold`
  makes it acknowledge receipt directly to init and hold its reply. init's release goes straight to
  A's own endpoint, never through VFS, so it runs while VFS is blocked in its backend receive.
  - Per repetition: an unloaded STATX of `/ram/b/vp1-f0` first; then client 0 issues the held
    STATX; after A's acknowledgement client 1 issues the STATX of mount B; init sleeps
    `HOLD_NS` = 300 ms and releases A.
  - Recorded per repetition: A at the backend, B issued, release sent, release seen at A, A done,
    B done, and the unloaded B latency.
  - The grader's BLOCK rule checks the order (A at the backend < B issued < release ≤ release
    seen at A < A done) and every status. Whether B completed after the release is reported, not
    graded: it is the measurement.

**Pre-declared workload and sample plan** (`predeclared.txt` in the evidence, written before any
qualification or baseline boot, with the runner's and the five benchmark files' hashes):
- 3 clients, 3 rounds per boot. Per round and kind: one client alone, then the three clients
  released together at `now + 20 ms`.
- Kinds: STATX of `/ram/vp1-f<c>` (metadata), and 64-byte READs of `/ram/vp1-f<c>` at consecutive
  offsets, every byte checked by the client and digested for the grader.
- Per client per phase: 16 warm-up operations (untimed), then 128 timed operations, each timed by
  the client around the `vfs_client` call.
- 3 blocking repetitions per boot.
- Qualification: per port, four benchmark boots interleaved off, on, off, on (P1–P4), then the two
  controls. Baseline: one boot per port of the pre-gate image (A). That gives, per port and mode, 2
  boots × 3 rounds × 128 = 768 single-client and 2304 concurrent samples per kind.
- Every QEMU step runs alone: no build, test or other boot runs during a measurement.

**Trace mode, proven per run** (the grader's TRACE rule, four ways): the `VFS_REQUEST_TRACE mode=`
line; VFS's own NR 15 counter over every phase (0 when off, > 0 in every phase when on); the
per-request markers inside each phase (none when off); and the trace format strings in the built
`vfs_server` (`trace-binary.txt`: 0 in every off image, 5 in every on image).

**Controls** (each must fail exactly its target rule):

| control | change | must fail | x86_64 | AArch64 | RISC-V |
|---|---|---|---|---|---|
| `nc-trace-leak` | the traced image graded as off: a trace accidentally enabled | TRACE | detected | detected | detected |
| `nc-wrong-bytes` | ramfs corrupts every 37th READ completion; the clients stop checking and report success | BYTES | detected | detected | detected |

In `nc-trace-leak` the TRACE rule fails on all four proofs (mode line, binary strings, NR 15
counter, markers in every phase). In `nc-wrong-bytes` every client reports `ok=128 bad=0` and init
seals ok; only the grader's digests catch it (every READ phase).

**Results** (qualification run 1, P1–P4, and baseline run 2; raw samples `samples.json` per boot;
pooled by `scripts/vfs-perf-report.py`). ops/s is all completed operations over the summed phase
windows (for three clients, the aggregate); bytes/s counts returned READ bytes; p50/p99 are nearest
rank over every timed sample. *n/m*: the baseline's own grader predates the console count (see
below).

| port | op | clients | mode | boots | samples | ops/s (per-boot range) | bytes/s | p50 ms | p99 ms | VFS NR 15/op | console lines/op |
|---|---|---|---|---|---|---|---|---|---|---|---|
| x86_64 | STATX | 1 | off | 2 | 768 | 53.8 (51.6–56.1) | – | 18.0 | 38.6 | 0.000 | 279 |
| x86_64 | STATX | 1 | on | 2 | 768 | 46.7 (46.3–47.1) | – | 20.5 | 61.3 | 4.000 | 295 |
| x86_64 | STATX | 1 | baseline (A) | 1 | 384 | 67.1 (67.1–67.1) | – | 14.0 | 30.8 | 4.000 | n/m |
| x86_64 | STATX | 3 | off | 2 | 2304 | 59.5 (58.3–60.8) | – | 48.5 | 87.9 | 0.000 | 268 |
| x86_64 | STATX | 3 | on | 2 | 2304 | 52.5 (51.6–53.6) | – | 54.9 | 98.6 | 4.000 | 284 |
| x86_64 | STATX | 3 | baseline (A) | 1 | 1152 | 70.7 (70.7–70.7) | – | 39.0 | 71.8 | 4.000 | n/m |
| x86_64 | READ | 1 | off | 2 | 768 | 56.4 (52.9–60.4) | 3611 | 16.8 | 39.4 | 0.000 | 283 |
| x86_64 | READ | 1 | on | 2 | 768 | 50.8 (49.3–52.4) | 3253 | 19.0 | 44.9 | 3.034 | 295 |
| x86_64 | READ | 1 | baseline (A) | 1 | 384 | 70.7 (70.7–70.7) | 4526 | 13.2 | 30.8 | 3.034 | n/m |
| x86_64 | READ | 3 | off | 2 | 2304 | 57.0 (57.0–57.0) | 3651 | 50.4 | 87.3 | 0.000 | 276 |
| x86_64 | READ | 3 | on | 2 | 2304 | 51.6 (50.9–52.3) | 3302 | 57.7 | 95.5 | 3.034 | 288 |
| x86_64 | READ | 3 | baseline (A) | 1 | 1152 | 69.0 (69.0–69.0) | 4414 | 40.0 | 80.1 | 3.034 | n/m |
| aarch64 | STATX | 1 | off | 2 | 768 | 67.2 (66.9–67.5) | – | 12.9 | 26.7 | 0.000 | 469 |
| aarch64 | STATX | 1 | on | 2 | 768 | 59.3 (56.8–62.0) | – | 15.1 | 29.2 | 4.000 | 552 |
| aarch64 | STATX | 1 | baseline (A) | 1 | 384 | 51.2 (51.2–51.2) | – | 18.7 | 30.0 | 4.000 | n/m |
| aarch64 | STATX | 3 | off | 2 | 2304 | 65.6 (62.8–68.7) | – | 43.6 | 68.7 | 0.000 | 463 |
| aarch64 | STATX | 3 | on | 2 | 2304 | 57.4 (55.7–59.2) | – | 49.1 | 80.0 | 4.000 | 547 |
| aarch64 | STATX | 3 | baseline (A) | 1 | 1152 | 58.8 (58.8–58.8) | – | 46.2 | 82.8 | 4.000 | n/m |
| aarch64 | READ | 1 | off | 2 | 768 | 59.5 (58.8–60.3) | 3810 | 15.5 | 28.6 | 0.000 | 492 |
| aarch64 | READ | 1 | on | 2 | 768 | 57.3 (56.4–58.1) | 3665 | 15.4 | 29.5 | 3.034 | 554 |
| aarch64 | READ | 1 | baseline (A) | 1 | 384 | 56.0 (56.0–56.0) | 3587 | 15.2 | 31.6 | 3.034 | n/m |
| aarch64 | READ | 3 | off | 2 | 2304 | 59.5 (58.0–61.0) | 3807 | 47.3 | 76.4 | 0.000 | 521 |
| aarch64 | READ | 3 | on | 2 | 2304 | 55.4 (53.5–57.4) | 3545 | 50.4 | 86.2 | 3.034 | 584 |
| aarch64 | READ | 3 | baseline (A) | 1 | 1152 | 53.9 (53.9–53.9) | 3446 | 51.4 | 84.2 | 3.034 | n/m |
| riscv64 | STATX | 1 | off | 2 | 768 | 5.0 (5.0–5.0) | – | 193.7 | 358.6 | 0.000 | 747 |
| riscv64 | STATX | 1 | on | 2 | 768 | 4.9 (4.9–4.9) | – | 200.7 | 392.2 | 4.000 | 775 |
| riscv64 | STATX | 1 | baseline (A) | 1 | 384 | 5.1 (5.1–5.1) | – | 193.5 | 371.6 | 4.000 | n/m |
| riscv64 | STATX | 3 | off | 2 | 2304 | 5.6 (5.4–5.8) | – | 524.4 | 944.5 | 0.000 | 664 |
| riscv64 | STATX | 3 | on | 2 | 2304 | 5.6 (5.5–5.6) | – | 537.8 | 896.2 | 4.000 | 683 |
| riscv64 | STATX | 3 | baseline (A) | 1 | 1152 | 5.8 (5.8–5.8) | – | 515.6 | 804.0 | 4.000 | n/m |
| riscv64 | READ | 1 | off | 2 | 768 | 4.7 (4.4–5.0) | 298 | 208.6 | 375.7 | 0.000 | 764 |
| riscv64 | READ | 1 | on | 2 | 768 | 4.8 (4.8–4.9) | 310 | 203.7 | 390.0 | 3.034 | 773 |
| riscv64 | READ | 1 | baseline (A) | 1 | 384 | 5.1 (5.1–5.1) | 327 | 192.6 | 356.9 | 3.034 | n/m |
| riscv64 | READ | 3 | off | 2 | 2304 | 5.3 (5.0–5.7) | 339 | 554.8 | 947.1 | 0.000 | 673 |
| riscv64 | READ | 3 | on | 2 | 2304 | 5.6 (5.6–5.6) | 358 | 529.4 | 862.6 | 3.034 | 683 |
| riscv64 | READ | 3 | baseline (A) | 1 | 1152 | 5.6 (5.6–5.6) | 359 | 537.9 | 845.6 | 3.034 | n/m |

Per completed operation, identical in every boot, mode and port (VFS's own counters): 1.000 NR 6
backend call, 1.000 backend receive, 1.000 NR 7 reply, 1.000 NR 21 op 0 (the caller's session).
NR 21 op 1 (liveness of every other session with descriptors) is 0 for STATX and one-client READ
and 1.986 per concurrent READ, when the two other clients hold descriptors. VFS NR 15 per
operation: **0 with the trace off**, 4.000 per STATX and 3.034 per READ with it on and in the
baseline.

**Cross-mount blocking.** In **45 of 45 repetitions** (every port, every mode, the baseline
included), B's request to the healthy mount completed after A's release, and after A's own
completion (9–258 ms after A). `sup-1`'s 12 repetitions agree (12 of 12).

| port | mode | reps | B done after A released | B issued→done ms | B done after release ms | B unloaded ms |
|---|---|---|---|---|---|---|
| x86_64 | off | 6 | 6/6 | 650–763 | 26–46 | 16–23 |
| x86_64 | on | 6 | 6/6 | 378–763 | 31–40 | 15–24 |
| x86_64 | baseline (A) | 3 | 3/3 | 341–736 | 26–35 | 12–21 |
| aarch64 | off | 6 | 6/6 | 339–360 | 23–26 | 12–20 |
| aarch64 | on | 6 | 6/6 | 349–375 | 20–32 | 11–17 |
| aarch64 | baseline (A) | 3 | 3/3 | 338–364 | 28–32 | 17–24 |
| riscv64 | off | 6 | 6/6 | 641–839 | 311–520 | 106–324 |
| riscv64 | on | 6 | 6/6 | 575–870 | 249–470 | 94–270 |
| riscv64 | baseline (A) | 3 | 3/3 | 644–734 | 290–393 | 177–226 |

*B issued→done* is B's latency while A is held; *unloaded* is the same STATX with nothing held,
in the same repetition. B's latency is the hold plus the tail after the release. The time from
B's issue to the release (init's 300 ms `clock_nanosleep` after it told client 1 to issue) was
306–346 ms on AArch64, 242–355 ms on RISC-V and 312–723 ms on x86_64, whose sleep sometimes ran
long; B never completed while A was held.

**Reading the numbers.**
- **F12 logging.** With the trace off VFS makes no NR 15 call and carries no trace format string,
  in every boot of every port. The paired, interleaved boots show the cost of the trace on x86_64
  and AArch64: in every kind and client count, every off boot is faster than every on boot. The
  pooled difference is 9–13% on x86_64 (STATX 53.8 vs 46.7 ops/s with one client, 59.5 vs 52.5 with
  three) and 4–13% on AArch64 (STATX 67.2 vs 59.3 and 65.6 vs 57.4; READ 59.5 vs 57.3 and 59.5 vs
  55.4). On RISC-V the difference is inside the boot-to-boot spread.
- **The kernel's console dominates.** Every operation costs 268–283 kernel console lines on
  x86_64, 463–521 on AArch64 and 664–764 on RISC-V with the trace off (counted between each
  phase's begin and end lines and divided by VFS's request count): the split-lock, receive and
  dispatch markers of every syscall on the path. The trace adds 12–16 lines per operation on
  x86_64, 63–84 on AArch64 and 8–28 on RISC-V. On QEMU the console, not VFS's formatting, sets
  the latency floor.
- **Cross-run drift.** The baseline boots ran about 3.5 hours after qualification run 1's paired
  boots. On x86_64 the baseline (ungated, the same console lines per operation as the on image:
  294 vs 295) ran faster than either candidate mode; on AArch64 it ran slower than off. Only
  boots interleaved in one run are compared. A supplementary x86_64 run (`sup-1`, after base-2,
  outside the pre-declared plan) booted A, off, on and A back to back. The two boots of the same
  baseline image gave 52.4 and 65.6 STATX ops/s with one client: the same image varies by 25%
  between consecutive boots. In it, off (69.0) again beat on (59.7), in all four kinds and client
  counts, and both baseline boots. `sup-1` is a check on the comparison, not part of the pooled
  results.
- **Concurrency.** Three concurrent clients get the same aggregate throughput as one, and each
  waits about three times as long (x86_64 off STATX: p50 18.0 ms alone, 48.5 ms with three). VFS
  serves one request at a time.
- **Backend logging.** ramfs logs `RAMFS_READ_OK` once per READ. That is backend logging, outside
  F12's VFS scope, and the same in both modes. PM's supervisor poll (tid 2) logs about five lines
  per tick in every mode, including user-rt's timed-receive diagnostic
  (`USER_RT_RECV_AFTER_SYSCALL`); VFS uses no timed receive.

**Accounting per completed operation** (inline path; trace off).
- **IPC legs** (measured by VFS's counters for VFS's legs; source-derived for the client's and the
  backend's):

  | process | calls | how known |
  |---|---|---|
  | client | NR 6 to VFS with its reply endpoint, blocking receive of the reply | source (`vfs_client.rs`) |
  | VFS | receive of the request, NR 21 op 0, NR 6 to the backend, blocking receive on the backend reply endpoint, NR 7 to the client, NR 21 op 1 per other session with descriptors | measured (counters) |
  | backend | receive of the request, NR 7 reply | source (`fs/common/vfs_service.rs`) |

  Four message transfers per operation (client→VFS, VFS→backend, backend→VFS, VFS→client); a direct
  client→backend call would be two. The benchmark adds two NR 18 clock reads per operation in the
  client, outside VFS.
- **Payload copies** (source-derived, copy sites, not measured; the compiler may elide some). For a
  64-byte READ the data bytes are copied 11 times between ramfs's file and the client's buffer:
  ramfs 3 (file → inline buffer, `VfsCompletion::encode`, `Message::with_header`); kernel 2 (one
  per message transfer carrying them); VFS 4 (user-rt's receive decode, `router.rs` `forward`'s
  owned copy, `encode`, `with_header`); client 2 (receive decode, `vfs_read_with` into the caller's
  buffer). VFS's own share is 4 user copies and one kernel transfer. A STATX carries no data.
- **Mapping operations:** none. The inline path (at most `VFS_INLINE_READ_MAX` bytes) maps nothing.
- **Not measured:** context switches and CPU time per operation.
- **Clock and placement.** Latency and phase windows are the guest's `CLOCK_MONOTONIC` (NR 18, ns),
  read by the client around each call and by init around each phase. There is no CPU pinning: two
  vCPUs, and every thread runs on its kernel-assigned home CPU. QEMU's TCG threads are not pinned
  on the host either.

**F12 verdict.**
- **Logging: closed.** VFS's per-request trace is opt-in, the disabled path evaluates and formats
  nothing and makes no NR 15 call (0 in every phase of the 6 off benchmark boots and the 3
  `nc-wrong-bytes` boots, three ports; 0 trace strings in every off binary), every consumer of
  the gated markers builds them in, and each benchmark boot proves its mode.
- **Blocking: recorded for VFS-SESSION1.** A request to a healthy mount waits for an unrelated held
  backend on every port, in every repetition. VFS-SESSION1 repeats this comparison with the same
  workload, runner and report; a session design should make B complete before A's release.

**Recorded, not repaired here.**
- **F16.** A refused reply leaves a dead reply capability in the replier's CNode.
- **F18.** NR 6 has no send timeout, so a sender can park on a full endpoint.

**RISC-V census.** The `vfs-perf-witness` workload owes four more image-11 spawns (mount B and the
three clients) and one NR 6 delivery line per `IPCCALL_DELIVER_SPLIT_OK`, each `finalized=1`, with
no park (`scripts/riscv64-workload-obligations.py` `perf`; fixture
`scripts/fixtures/riscv-workload/vfs-perf-witness.txt` from `dev1-riscv64`; 25 census tests).

**Tests.**
- `tests/vfs_perf_scope.rs`, 7: the Rust workload is the grader's; nothing is logged inside a
  phase; the profiles differ only by their own feature; every routine marker is behind the gate,
  with no effect in its arguments; the trace-reading witnesses build the trace and nothing else
  does; the report self-test; the grader self-test.
- `grade-vfs-perf.py` self-test, 23 cases (both controls, the trace modes, LOST, BLOCK order and
  status, wrong digests, missing samples). `vfs-perf-report.py` self-test.
- `yarm-user-rt` 162 (the `log_if!` tests included); ramfs's fixture tests pin four digests.
- `riscv_split_census` 25; the RISC-V workload helper, 94 cases.

**Dev boots** (evidence `runs/`, each with its disposition):

| run | result | disposition |
|---|---|---|
| `dev0-x86_64` | benchmark and blocking ran to `VP1_SEAL`; `VP1_BLOCK` overran the 192-byte printk record | superseded; split into `VP1_BLOCK_T`/`_D`, 10 samples per line, grader written |
| `dev1-x86_64` | grade ok on the pre-gate VFS: 4.0 NR 15 per STATX, 3.03 per READ; B after release 3/3 | passing dev run |
| `dev1-aarch64` | grade ok, B blocked 3/3; hosted tests ran during the boot | passing, numbers discarded |
| `dev1-riscv64` | grade ok; the core census failed (9 NR 29 where 5 are owed, 3 NR 6 delivery lines) | failed; the workload's obligations and fixture added |
| `dev2-x86_64-off` | 0 VFS NR 15, 0 trace strings; showed ~280 console lines per operation | passing dev run; console count added to the grader |
| `dev2-x86_64-on` | 4.0 / 3.03 NR 15, 5 trace strings | passing dev run |
| `devnc-nc-trace-leak-x86_64` | TRACE failed on all four proofs | control detected (dry run) |
| `devnc-nc-wrong-bytes-x86_64` | clients `ok=128 bad=0`, BYTES failed | control detected (dry run) |

**Qualification and measurement runs** (evidence `wip/vfs-perf1-evidence`):

| run | commit | result | disposition |
|---|---|---|---|
| base-1 | `9d31d82f` | the runner's resume point matched no step, so nothing ran | void; rerun as base-2 |
| qual-1 | `931a71d1` | **passed**: all 73 steps; the one nonzero exit is the inherited `yarm-control-plane-servers` guards. Every boot strict SMP2 on all three ports: the core boot (`mode=off`), P1–P4, both controls detected, and the storage (`W_st1`), lifetime (`W_life`), fd (`W_fd`) and mount (`W_1b`) regressions | qualifying run |
| base-2 | `9d31d82f` | one strict benchmark boot per port, grade 0 failures, strict core smoke rc 0 | the baseline |
| sup-1 | `9d31d82f`, `931a71d1` | post hoc, x86_64 only: A, off, on, A back to back, strict SMP2, each grade 0 failures, core smoke rc 0, D2 `ok`. STATX one client 52.4, 69.0, 59.7 and 65.6 ops/s; off beat on in every kind | supplementary check of cross-run drift, not pooled |

D2 over every boot of qual-1 (33) and base-2 (3): `ok`, 7 races in all (the fd and lifetime
witnesses), all recovered, none unverified. The strict core smoke of every benchmark, control and
regression boot returned 0 (30 of 30 in qual-1, 3 of 3 in base-2), as did each core boot, so the
RISC-V census passed in each.

**Verdict: QUALIFIED** on `931a71d1`. F12's logging part is closed; its blocking part is the
recorded baseline for VFS-SESSION1.

**Inherited, unchanged.**
- `yarm-control-plane-servers --lib`: `sup_l5b` and `sup_l6b` fail as on the base (280 passed,
  2 failed).
- `yarm-fs-servers --lib` passed in qual-1; its initramfs startup-slot race (STORAGE-TRANSPORT1)
  appears only in parallel runs.

**Limits.**
- QEMU TCG only; numbers move with the host between runs, so only interleaved boots are compared.
- One backend kind (ramfs), the inline path, 64-byte reads, one metadata operation.
- No CPU placement control, no context-switch or CPU-time measurement.
- Copy and leg counts outside VFS are from source.

**Repeating it (VFS-SESSION1).** Build the candidate with `vfs-perf-witness` and run
`scripts/qemu-vfs-perf-smoke.sh <arch> 2 off|on` strict, interleaved, then
`scripts/vfs-perf-report.py --markdown */samples.json`. The evidence branch carries the runner
(`vp1_qual.sh`), every boot's `samples.json`, grade and logs, and this run's dispositions.
