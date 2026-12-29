<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Results

Candidate `551b337d06f6eebf8795220d09e308248dd940eb`. **Qualified: 138 checks, none failed** (`results/verdict.txt`), in the third verdict; the first two are in `ATTEMPTS.md`.
The boots and hosted runs are of `b623e0fb`. The candidate adds one commit in two grader files; the images built from both are the same files.

| Check | Result |
|---|---|
| CI on `551b337d` | `compatibility-gates` 52619775401, 22 jobs; `core-qemu-smoke` 52619772540, 6 jobs: all pass |
| `yarm` suite, two profiles | each: 7575 selected, 7575 passed, 0 failed, 3 ignored |
| receive and VM tests, unpatched | 73 + 15 + 11 + 22 = 121 passed, none ignored |
| hosted negative controls | 16 patches, 19 pairs of patch and test: each fails its own assertion |
| live negative controls | x86_64 `shared_page_refused` and RISC-V `inferred_claim`: both refused by PARK, at the row that shows the defect |
| parked witness, two CPUs, three ports | ok: 8 sleeps, 7 outputs written by the deliverer, 12 private copies on each port |
| full endpoint (`park`) with the stricter grader | ok on three ports, 20 requests and 20 answers each |
| settlement boot | ok on three ports, no failure line; RISC-V census 659 deliveries, 0 failures |
| guards, local suites | 11 of 11; 4 of 4 |

## Live rows and what each is

| Row | Receive | Sender | Route |
|---|---|---|---|
| writable | NR 2 with metadata, no fork | NR 1 | in the sender's call |
| plain, grant | NR 2 | NR 1, the second with a capability | in the sender's call |
| timed | NR 5 with a deadline | NR 1 | in the sender's call |
| legacy | NR 5 without metadata | NR 1 | in the sender's call |
| again | NR 2 without metadata | NR 1 | queued; told to receive again, as designed |
| call | NR 2 | NR 6 | direct |
| reply | a caller asleep in NR 6 | NR 7 | direct |

Not forced live, only hosted: a fork during the output, no frame, object or slot, a CPU that does not answer, a deadline or an exit that meets a delivery, a replaced endpoint,
NR 6 by the queued route into a forked page, NR 7 with a capability, the fault report. The settlement boot delivers the queued form of NR 6 659 times on RISC-V, into writable memory.

## Cost

Time from the start of a delivery's output to its end, page copies included, from the witness (`results/cost.txt`). QEMU emulation with a verbose console; one boot each, so a range and no statistics.

| | writable | two shared pages |
|---|---|---|
| x86_64 | 0.16 ms | 0.45 to 3.8 ms |
| AArch64 | 0.21 ms | 0.74 to 6.0 ms |
| RISC-V | 0.23 ms | 2.0 to 29.5 ms |

Operations: writable, one hold of ranks 3, 5 and 6, no allocation, no invalidation. Each shared page: one frame, one object, one slot, one copy with no lock, its invalidations, and one more look. At most
16 looks. No wait for a CPU with a lock held.

| Release kernel | text, base | text, now | bss |
|---|---|---|---|
| x86_64 | 1721756 | 1741204 (+19448) | +8396 |
| AArch64 | 1181553 | 1199921 (+18368) | +8832 |
| RISC-V | 947873 | 964389 (+16516) | +8826 |

Stack (`results/sizes/stack-diff.txt`): the delivery itself has the largest new frame, 1112 bytes on x86_64, 1168 on AArch64, 1248 on RISC-V. The direct request and reply frames grow by 288 to 384 bytes, to at
most 1312. On RISC-V the compiler now puts the 8 KB frame of address-space teardown into callers that used to call it. `init_state_into` grows by 8192 bytes for the TCB's new field; it runs once, at boot.
One compiler warning fewer than the base on every port.
