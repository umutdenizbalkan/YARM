#### VFS-SESSION1 (from `34522275`; tested candidate `67739b1c`)

Three things on top of VFS-PERF1:
- a benchmark console quiet enough to measure VFS;
- a VFS in which a healthy mount makes progress while another is stalled;
- a delegated RAMFS file session whose I/O bypasses VFS.

Every number is a QEMU measurement (TCG, `-smp 2`, strict) on the guest's `CLOCK_MONOTONIC`. Claims
are labelled *live* (graded from boot logs), *hosted* (`cargo test`) or *source* (code reading
or a source guard).

**Commits** (branch `wip/vfs-session1`, ancestry `34522275` → …):

| commit | checkpoint | what |
|---|---|---|
| `bad1dbaf` | 1/3 | kernel feature `console-quiet`: `yarm_log!` becomes a dead branch that counts; `KCONSOLE_MODE` / `KCONSOLE_QUIET suppressed=` lines; benchmark OPEN/CLOSE and CAL phases; grader rule CONSOLE; profiles `sync-verbose`, `sync-quiet`, control `nc-console-leak` |
| `683843e8` | 1b/3 | the AArch64 exception-kind console line behind the same gate |
| `58f1582f` | 2a/3 | F16 kernel repair: a refused NR 7 whose record incarnation is dead frees the replier's slot |
| `141a5687` | 2b/3 | VFS lanes: per-mount dispatch, admission, backpressure, outbox settlement; progress and F16 witnesses; controls `nc-sync-router`, `nc-f16-leak` |
| `909df1b5` | 2c/3 | census and scope guards kept exact (`Locked::with` → `with_lock`, instance pins) |
| `5e553eae` | 2d/3 | rustfmt of 2a–2c (layout only) |
| `533bcd91` | 2e/3 | **VS1-K1** kernel + runtime repair (below) |
| `64ff9d7e` | 2f/3 | full-queue witness bound anchored at the proven-full point; A's stall 3 s |
| `97975533` | 3/3 | delegated RAMFS file sessions (inline + registered); direct witness and controls (first candidate, qual-1) |
| `74eabe56` | 3b | grader: under the synchronous-router control, the direct witness's checks that need VFS fold into PROGRESS |
| `f5c93e82` | 3c | **VS1-K2** kernel repair (below) |
| `3424e9fc` | 3d | lifetime grader names VFS as a process (its lane threads release) |
| `8a2cddfe` | 3e | fd and lifetime witnesses excuse, and count exactly, the settled-reply line of an injected stale reply |
| `2d2b71ea` | 3f | AArch64 benchmark boot gets the smoke's own time bound (`IDLE_MAX_SECS`) |
| `9f8227ed` | 3g | benchmark smoke excuses, and grader rule REFUSED bounds, the abandoned callers' refusals |
| `018e9af5` | 3h | witness time bounds ×8 in an instrumented (verbose) image |
| `b3067742` | 3i | RISC-V census owes the benchmark image its witnesses' clients, exits and parked sends |
| `c290b5d6` | 3j | full-queue witness re-reads VFS's counters until the parked send shows (candidate of qual-2) |
| `b1e2aa3e` | 3k | the exit round's deadline and the witnesses' remaining fixed waits stretch too (candidate of qual-3) |
| `67739b1c` | 3l | the fd witness's fork window 3 s → 15 s (the tested candidate; qual-3b) |

**Checkpoint 1 — quiet console** (mechanism: commit messages above; contract: VFS.md §3.5).
- The quiet image's mode is proven per boot (CONSOLE rule):
  - `KCONSOLE_MODE mode=quiet` in the log;
  - the provenance-recorded feature;
  - zero kernel-console lines between the phase brackets except the counted residual sources;
  - `KCONSOLE_QUIET suppressed=N` per bracket.
- Correction to VFS-PERF1's console figures: PERF1 counted the blank lines that CR normalization
  of the serial log creates. Its "console lines/op" column is 2× the real count (3× on RISC-V).
  The PERF1 conclusion (the console dominates) stands.
- A quiet image's core-smoke rc is recorded, not graded: its kernel markers are compiled out. The
  instrumented (verbose) boots and the strict core boot of each port carry D2 and the core checks.

**Checkpoint 2 — cross-mount progress (F12 blocking, F18, F16).**
- Mechanism (`doc/VFS.md` §3.6):
  - VFS's dispatcher alone receives and replies.
  - A lane thread per mount with its own reply endpoint makes that mount's backend calls. Lane 0
    uses VFS's reply endpoint; other lanes use the backend's spare reply endpoint, staged by init
    with the mount.
  - Admission per lane is 1 running + 4 waiting, else `BUSY` (11).
  - A lane posts its reply in an outbox and wakes the dispatcher with a timed NR 1 on VFS's own
    endpoint, re-sent until delivered.
  - The dispatcher never makes an NR 6, so a lane parked on a full backend endpoint (F18) parks
    only its own mount.
  - A lane's backend receive is blocking on purpose. A receive deadline on a reply endpoint is the
    kernel's deadline for the reply itself (it settles the record), so a timed receive would
    abandon a slow backend's answer. Measured in dev (`hang1`/`hang2`): it failed full_b and every
    abandon round.
- F16 (`58f1582f`, kernel, isolated): live, the CNode of VFS stays flat through the timeout and
  exit abandon rounds; `nc-f16-leak` fails F16.
- Witness: held and full-queue repetitions, recovery after each, abandon rounds (timeout and
  exit). Grader rules PROGRESS, PROGRESS_FORM, F16, TRUNCATED and TRACE (with the RECOVERY set).

**VS1-K1 — a kernel defect found by the lanes, repaired in `533bcd91`.**
- Symptom (live, x86_64, before the repair): about one boot in four or five hung at start-up.
  - Every capture had VFS lane 0, a non-main thread, still in its blocking receive on its reply
    endpoint after initramfs's NR 7 to it had returned `Ok`.
  - Initramfs logged the grant delivered; the dispatcher was idle in its receive.
  - The stall watchdog captured it: `VFS_STALL lane=0 stage=2 op=25 age_ms=3351`.
  - Unrepaired boots without the 1 s diagnostic thread: 3 of 12 hung (hang0, hangB0–B3, hangE0–E7).
  - A diagnostic build with a 1 s VFS watchdog thread hung in 0 of 12. The race window depends on
    timing.
- Cause (source):
  - NR 7's split route takes the queued mode when the caller has not yet armed its receive.
  - A caller that publishes itself as the reply endpoint's waiter between that classification and
    the commit is taken out of the waiter table by the commit, which queues the reply.
  - It was then "woken" by a bare scheduler enqueue whose result was discarded. That leaves it
    `Blocked`, which the dispatcher refuses (`BlockedUnfinalized`), and it is no longer anyone's
    waiter.
- Kernel half: the taken waiter is woken through the undelivered-waiter wake the send side
  already used (`wake_taken_endpoint_waiter_split`). It gets `WouldBlock` in its saved context,
  then `Runnable`.
- Runtime half (found live in `hangF7`, kernel half alone):
  - `ipc_recv_v2` answered the undelivered wake with `Ok(None)`.
  - VFS's lane read that as "no reply" and abandoned a CLOSE; the reply stayed queued.
  - Every later lane-0 call then received the previous call's reply (`WrongOp`), and later image
    spawns failed.
  - The blocking `ipc_recv_v2` now receives again on `WouldBlock`.
- Residual, recorded: timed receives fold `WouldBlock` into their timeout answer.
- Evidence:
  - hosted: kernel `vs1_k1_*` (the baseline reproducer keeps the defect's outcome), user-rt
    `vs1_k1_recv_again_tests`, and the moved one-wake-body guard;
  - live after both halves: round G, 6 of 6 boots on three ports, and the qualification boots
    below.

**Full-queue witness bound (`64ff9d7e`).**
- Dev boots failed `full_b` because init's fill of A's endpoint took up to ~785 ms out of a 1 s
  bound counted from A's ack. B itself completed ~6 ms after issue (`VS1_FULL_STEPS`).
- The bound now starts at the proven-full point, A stalls 3 s, and the bound closes 200 ms before
  the stall's end. The grader's rule is unchanged.
- Client 1's issue latency after the fill (174–805 ms in dev boots) was not explained. It is
  reported, and it does not affect the claim.

**Checkpoint 3 — delegated RAMFS session** (`doc/VFS.md` §3.7).
- Open goes through VFS, with the owner named by the kernel, and is bound to the process
  incarnation, the VFS descriptor (OFD), the backend instance, the slot generation (from the
  instance epoch) and the rights.
- Each direct request is authenticated by NR 21 op 0.
- Inline I/O carries ≤104 bytes. Registered windows use ST1's ticketed regio with full
  descriptors and F15 discipline.

**VS1-K2 — a second kernel defect found by the lanes, repaired in `f5c93e82`.**
- Symptom (live, x86_64 SMP2, qual-1 `W_life`, the grant-lifetime regression):
  - `CAP_RELINQUISH_REFUSED tid=10007 cap=131082 reason=moved`: VFS's lane thread released its
    relay copy of a grant on one CPU while initramfs released the source copy on the other;
  - VFS parked the release (`step=Deferred parked=1`) and settled it only at its next request, so
    the witness's `success_2` checkpoint saw VFS still holding the grant.
  - Before the lanes, VFS released on the thread that served its next request; the window was not
    observed.
- Cause (source): NR 22 plans from a snapshot of the delegation-link table and commits in a
  separate rank-4 acquisition. The commit re-checks every planned link and refuses whole (`Moved`
  → `WouldBlock`) when one changed. A neighbour's release of the same chain, committing in between,
  rewrites exactly those links. Nothing was mutated and nothing was pending on the slot.
- Repair: the whole transaction (plan, checks, commit) runs again while the commit finds the links
  moved, at most `RELINQUISH_ATTEMPTS` (4) times, logging `CAP_RELINQUISH_REPLAN`. Every other
  refusal is answered at once, as before.
- Evidence: *hosted* — five kernel `vs1_k2_*` tests:
  - the baseline reproducer keeps one attempt's `Moved`;
  - the deterministic interleaving runs the source's real NR 22 on the split route between the
    relay's plan and commit, and the relay plans again and commits;
  - a table that moves under every attempt still answers `Moved` and mutates nothing;
  - a table that settles within the bound commits;
  - only a moved table is planned again. *Live* — the window was **not reproduced** after the repair:
  every post-repair boot logged zero `CAP_RELINQUISH_REPLAN`, so the live evidence is only that
  `W_life` passes and no `reason=moved` refusal appears. The repair is evidenced as hosted only.
- Recorded gap (`KERNEL_UNLOCK_DEFERRED_DEFECTS.md`): a replan does not check for links *added*
  since the plan; not reached by any current path.

**Witness, smoke and grader repairs after qual-1 (3b, 3d–3j).**
qual-1 (candidate `97975533`) stopped after its x86_64 sequence; dev boots on AArch64 and RISC-V
then showed that several checks graded the witness's own design rather than the claim. Each is a
grading or bounding change; none relaxes a claim:
- 3b: the synchronous-router control failed PROGRESS as intended but was not credited, because the
  direct witness's checks that need VFS (A's recovery in the window, VFS counters, the OPEN handoff)
  failed as consequences. Under `--progress-expect sync` they now fold into PROGRESS; the direct
  I/O itself is graded unchanged.
- 3d: VFS's releases come from its lane thread since the lanes; the lifetime grader matched by TID
  and missed them. It now matches by process.
- 3e, 3g: lines that the witnesses provoke on purpose (an injected stale reply; the abandoned
  callers' refused late replies) tripped only the AArch64 core smoke's blocker scan. Each smoke
  excludes exactly those anchored line forms, and the graders require them in exactly the expected
  number from the expected thread — rule REFUSED: refused = failed settled = abandoned callers = 18
  (3 × 5 + 2 + 1) per lanes boot; session failures and identity refusals at most the exit round's
  callers and only inside it.
- 3f: the AArch64 benchmark boot was cut at the core smoke's 180 s plain-boot bound; it now uses
  the stated budget, and still stops at `VP1_SEAL`.
- 3h: on a verbose RISC-V image one VFS operation takes 0.7–2 s of guest time, so the witnesses'
  1 s / 3 s / 50 ms / 5 s bounds failed. In a verbose image they are ×8 (`time_scale=8` in
  `VS1_PROGRESS_BEGIN`); quiet images, which carry the acceptance claims, are unchanged (×1).
- 3i: the RISC-V census expected VFS-PERF1's nine spawns, no exits and no parks; it now derives the
  witnesses' clients, exits and the full-queue parks from init's own lines and ties each to it.
- 3j: in a verbose image, VFS's parked send to the full mount was not yet visible 20 ms after the
  request; init now re-reads until it shows (bounded by half of B's window).
- 3k (found by qual-2): 3h missed a literal. The exit round's client X had a fixed 20 ms deadline;
  on the verbose RISC-V image it expired before VFS's dispatcher received X's request, VFS found the
  reply already settled (`VFS_SESSION_UNKNOWN sender_tid=10015`) and the request never reached the
  held mount (`acked=0 released=0`). VFS behaved as specified. That deadline, the exit round's queue
  wait, `settle_vfs`'s poll period and the direct witness's handoff deadline and post-exit wait are
  now ×`TIME_SCALE`; quiet images compute the same values.
- 3l (found by qual-3): VFS-CORRECT1C's fork case. After fork, init and its child share init's one
  reply endpoint, so the parent sleeps a fixed window before calling VFS and the grader checks that
  the child exited first. On RISC-V the child's five VFS requests took about 3.2 s against the 3 s
  window (the first RISC-V W_fd boot on the lanes, which add hops to every request); the parent's
  STATX raced the child's last request and the replies crossed. The grader caught it. The window
  is now 15 s; a too-short window still cannot pass.

**Acceptance — live, strict SMP2, every port, every benchmark boot of qual-3** (12 boots: P1–P4 ×
x86_64, AArch64, RISC-V; images bound to `67739b1c` by qual-3b's identity check).
1. *A healthy mount makes progress while another is stalled* (PROGRESS). In each boot, three
   repetitions with A holding a request and three with A's endpoint provably full (8 frames
   accepted, VFS's sender to A parked in NR 6, `vfs_in_send=1`): B's STATX and a fresh OPEN reach B's
   backend and complete before A is released (held) or before A's stall ends (full), then a fresh
   STATX of A succeeds (recovery). 36 of 36 held and 36 of 36 full repetitions. Quiet images
   (the claim), B's STATX / OPEN completion after issue:

   | port | held: STATX / OPEN ms | full: STATX / OPEN ms | full: B done before A's stall end |
   |---|---|---|---|
   | x86_64 | 3.1–3.7 / 7.3–8.2 | 3.4–6.5 / 7.8–14.5 | 2.23–2.39 s early |
   | AArch64 | 2.1–4.1 / 4.8–9.2 | 2.4–4.5 / 5.3–7.8 | 2.93–2.94 s early |
   | RISC-V | 3.5–8.8 / 9.2–21.9 | 2.5–9.4 / 5.7–20.7 | 2.94–2.97 s early |

   Verbose images pass the same checks with ×8 bounds (RISC-V B OPEN 0.8–2.1 s).
   VFS-PERF1's baseline on the same workload: B waited for A's release in every repetition on
   every port. The PERF1 blocking phase still runs (300 ms hold, unscaled): B completed before A's
   release in 6/6 quiet repetitions per port (`b_done-release` −627 to −786 ms on x86_64), and in 3/6
   on the verbose RISC-V image, where one B operation outlasts the 300 ms hold.
   *Control:* `nc-sync-router` (the synchronous router, lanes off) fails PROGRESS and only PROGRESS
   on all three ports (7 findings each: B not served while A held or full; VFS's counters
   unanswerable).
2. *An open RAMFS file does direct client↔backend I/O with zero VFS payload forwards* (DIRECT,
   graded while A is held). Every direct operation of every boot: one request and one completion;
   every byte checked; VFS's request, backend-call and reply counters unchanged across the window
   (`vfs_d_req = vfs_d_nr6 = vfs_d_nr7 = 0`); registered reads/writes (4000 B, 3000 B, 7840 B at EOF)
   carry 0 file bytes in IPC payloads and copy nothing in the wrapper; the client makes no mapping
   syscall; the backend makes 1 map call at registration and 0 in steady state; inline I/O (≤104 B)
   carries exactly its bytes once. 72 of 72 operations (6 per boot).
   *Controls:* `nc-direct-relay` (data relayed through VFS) fails DIRECT on all three ports (plus
   D_SEMANTICS on the relayed semantic checks); `nc-direct-bytes` (backend corrupts bytes) fails
   DIRECT, D_SEMANTICS and SWEEP; `nc-direct-nogen` (the registration table stops checking the slot
   generation) fails D_FAILURES: a stale registered window is accepted (`stale_reg` status 0).
3. *F16* — VFS's CNode stays at its pre-round occupancy (13 slots) through three timeout abandon
   rounds and the exit round on every boot, with the kernel freeing one dead reply slot per
   abandoned reply (5, 5, 5, 2). *Control:* `nc-f16-leak` (2a reverted) fails F16 and only F16 on
   all three ports: 13 → 18 → 23 → 28 → 30 slots, 0 freed.
4. *Semantics and failure cases* (D_SEMANTICS, D_FAILURES): cursor and positioned reads/writes,
   short and zero reads at EOF, close, a second OPEN, re-registration; refusals with exact status for
   a missing right (14), a stale descriptor (12), a foreign descriptor (13) and a stale registered
   window (generation mismatch); owner exit (window and session released by VFS's reclaim); and the
   OPEN handoff abandoned by its deadline (rolled back at the backend) — all graded in every boot.

**C-1 — console cost** (predeclared pairing: sync quiet P1, P3 vs sync verbose P2, P4, interleaved,
per port; `vfs-perf-report.py`; QEMU TCG, guest `CLOCK_MONOTONIC`; 384 samples per kind and boot at
one client, 1152 at three; no CPU pinning, home-CPU placement, two vCPUs). One client, pooled over
two boots (per-boot ops/s range):

| port | op | quiet ops/s | verbose ops/s | quiet p50 / p99 µs | verbose p50 / p99 µs | console lines/op q / v |
|---|---|---|---|---|---|---|
| x86_64 | STATX | 352 (338–369) | 35 (31–40) | 2549 / 4344 | 24785 / 63658 | 0.0 / 236.9 |
| x86_64 | READ 64 B | 303 (272–342) | 34 (31–38) | 2764 / 4718 | 25811 / 59023 | 1.0 / 239.0 |
| x86_64 | OPEN+CLOSE | 157 (146–169) | 17 (16–19) | 2820 / 4799 (open) | 25782 / 58893 | 0.5 / 236.8 |
| AArch64 | STATX | 479 (446–517) | 32 (32–32) | 1683 / 3589 | 27862 / 55429 | 0.1 / 385.1 |
| AArch64 | READ 64 B | 452 (411–501) | 29 (28–31) | 1767 / 4010 | 31032 / 57232 | 1.1 / 397.9 |
| AArch64 | OPEN+CLOSE | 238 (232–244) | 15 (15–15) | 1731 / 3616 (open) | 30994 / 57487 | 0.6 / 385.9 |
| RISC-V | STATX | 343 (343–344) | 2.7 (2.6–2.7) | 2196 / 9329 | 362463 / 602260 | 0.7 / 416.0 |
| RISC-V | READ 64 B | 261 (233–296) | 2.6 (2.5–2.7) | 2889 / 10454 | 371661 / 604127 | 1.9 / 417.7 |
| RISC-V | OPEN+CLOSE | 134 (130–139) | 1.4 (1.4–1.4) | 3782 / 10744 (open) | 333843 / 601761 | 1.3 / 412.7 |

Bytes/s are ops/s × 64 for READ (e.g. 19369 B/s quiet x86_64). Three clients and the full table
(both client counts, VFS legs per operation, suppressed lines) are in the evidence
(`report-C1-qual-3.md`). Timing overhead (the CAL phase, two clock reads per sample): p50 59 µs
(x86_64), 79 µs (AArch64), 57 µs (RISC-V) quiet. *Correction to the predeclaration:* it names the
read kind "READ 4 KiB"; the workload (VFS-PERF1's, unchanged) reads 64 bytes per operation.

**C-2 — relay vs direct paths** (predeclared: quiet P1, P3 per port, 32 iterations per size and
method per boot; `vs1-direct-report.py`). Ops/s pooled over two boots; per operation: client
requests and file bytes in IPC payloads (relay counts both VFS legs):

| bytes | relay x86 / A64 / RV | inline x86 / A64 / RV | registered, amortized | registered, per op (map+unmap) | relay req, payload B | inline req, payload B | registered req, payload B |
|---|---|---|---|---|---|---|---|
| 103 | 115 / 171 / 111 | 828 / 910 / 1048 | 675 / 1053 / 1078 | 175 / 176 / 198 | 1, 206 | 1, 103 | 1, 0 |
| 104 | 108 / 184 / 104 | 961 / 960 / 718 | 965 / 978 / 685 | 190 / 195 / 153 | 1, 208 | 1, 104 | 1, 0 |
| 105 | 91 / 147 / 70 | 398 / 668 / 711 | 699 / 1005 / 944 | 143 / 187 / 150 | 2, 210 | 2, 105 | 1, 0 |
| 512 | 43 / 81 / 36 | 163 / 346 / 235 | 710 / 1349 / 753 | 148 / 210 / 223 | 5, 1024 | 5, 512 | 1, 0 |
| 4096 | 7 / 14 / 6 | 22 / 39 / 34 | 999 / 1367 / 693 | 196 / 215 / 132 | 40, 8192 | 40, 4096 | 1, 0 |
| 8192 | 4 / 6 / 3 | 12 / 20 / 17 | 932 / 987 / 741 | 190 / 200 / 182 | 79, 16384 | 79, 8192 | 1, 0 |

- The inline limit shows exactly: 104 bytes take one request, 105 take two.
- Registration amortizes: with a window registered once, 4096 B runs 98–143× the relay's ops/s.
  Registering per operation (map + unmap each time) costs about 3–6 ms at p50 (4–7 ms vs 0.5–1.1 ms
  amortized); it is slower than inline up to 512 B and faster from 4096 B.
- Separately accounted (per boot, µs): OPEN through VFS to a delegated session 4891–6853 (x86_64),
  3594–3793 (AArch64), 5460–9641 (RISC-V); warm registered read of 4000 B 1735–2694 / 2287–2345 /
  1263–1322; backend registration 1 map call, steady state 0; teardown is the CLOSE phase (C-1) and
  `VS1_D_END closed/released_windows`.
- p50/p99 per size are in `report-C2-qual-3.md` (per-boot ranges; the raw sweep samples are not
  logged, so percentiles are not pooled).

**Qualification runs** (evidence `wip/vfs-session1-evidence`):

| run | commit | result | disposition |
|---|---|---|---|
| qual-1 | `97975533` | hosted and the x86_64 sequence; W_life failed (VS1-K2 and the lifetime grader's TID match) | superseded by qual-2; repairs 3b–3j |
| qual-2 | `c290b5d6` | hosted, x86_64 and AArch64 complete (all OK); RISC-V core, P1, P3 OK; P2 verbose FAILED (the exit round's 20 ms deadline); stopped in P4 | superseded; repair 3k |
| qual-3 | `b1e2aa3e` | 73 steps; all OK except the inherited control-plane guards and RISC-V W_fd (the fork window); x86_64 W_st1 interrupted by a container restart | qualifying run with qual-3r1 and qual-3b |
| qual-3r1 | `b1e2aa3e` | x86_64 W_st1, W_life, W_fd, W_1b, resumed after the restart: all OK | part of the qualification |
| qual-3b | `67739b1c` | scope (3l touches only the fd witness), hosted, W_fd on three ports OK; every other qual-3/3r1 image rebuilt at `67739b1c` byte-identical (41 compares: 35 boots + 3 default images) | binds qual-3 to the tested candidate |

Controls (qual-3): all 14 detected for their predeclared rule (3 ports × sync-router PROGRESS,
f16-leak F16, direct-relay DIRECT; x86_64 direct-bytes DIRECT, direct-nogen D_FAILURES,
console-leak CONSOLE, trace-leak TRACE, wrong-bytes BYTES). D2 over every boot whose image keeps
the kernel's markers: 40 boots `verdict=ok`, 277 publish races, all recovered, 0 defects, 0
unverified; the 4 quiet AArch64 benchmark/control images carry no D2 markers (compiled out) and
their core rc is recorded, not graded. VS1-K2: `CAP_RELINQUISH_REPLAN` 0 and `reason=moved` 0 in
every W_life boot.

**Verdict: QUALIFIED** on `67739b1c` (qual-3 + qual-3r1, bound by qual-3b's identity check, + qual-3b).
F12 blocking: closed for VFS's router (a healthy mount progresses while another is held or full).
F16: closed (kernel, 2a). F18: contained, not removed — NR 6 still has no send timeout, but a parked
sender now parks only its own mount's lane. Direct RAMFS sessions: delivered with the acceptance
above.

**Inherited, unchanged.** `yarm-control-plane-servers --lib`: `sup_l5b` and `sup_l6b` fail as on
the base (289 passed, 2 failed in qual-3).

**Limits.**
- QEMU TCG only; only boots interleaved in one run are compared.
- Direct sessions exist for RAMFS only; other backends still relay through VFS.
- A lane's backend call is a blocking NR 6 (F18 contained per lane, not bounded).
- VS1-K2's repair is evidenced by hosted tests only; the race was not observed live after it.
- Verbose-image witnesses use ×8 bounds; the acceptance claims rest on the quiet images.
- No CPU pinning; no context-switch or CPU-time measurement.

**Tests (hosted, qual-3).** Kernel and workspace `--lib` 6832 passed (3 ignored), including the
VS1-K1 (`vs1_k1_*`) and VS1-K2 (`vs1_k2_*`) tests (35 in the focused run with `cap_relinquish` and
the sender-wake tests); `yarm-user-rt` 164 (`vs1_k1_recv_again_tests` included); `yarm-fs-servers`
619, with and without `vfs-perf-witness`, and the no-generation registration tests;
`vfs_perf_scope` 7; `vs1_console_quiet_scope` 4; `riscv_split_census` 26; `grade-vfs-perf.py`
self-test 90 cases (every rule and control, REFUSED included); the RISC-V workload helper 101
cases; the lifetime, fd, mount, correct, storage and D2 graders' self-tests. Every source gate
(contracts, ABI doc enforcement, codec freeze, service/kernel arch boundaries, ownership, TID
policy) passed.

**Evidence** (`wip/vfs-session1-evidence`): the predeclarations (qual-2, qual-3, qual-3b), every run
directory with its summary, per-step logs and DISPOSITION files, each boot's serial log,
`samples.json`, grades, features and artifact binding; the C-1 and C-2 reports; the runners
(`vs1_qual.sh`, `vs1_qual3b.sh`, `vs1_identity.sh`) and tools; the dev runs with dispositions;
`MANIFEST.sha256` and `OMITTED.sha256` (derived normalized logs and the x86_64 core smoke's shell
xtraces, by hash).

