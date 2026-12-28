<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Results

Candidate `56ca1ebf3f081c8f8d05413495545e5bc3da2a27`. Every predeclared expectation held on the first qualification run
(`results/verdict.txt`, 0 failures). CI on the same commit: `results/ci-candidate.txt`. Cost: `results/cost/`.

To check the verdict again: `gunzip -r live` in a copy, then `python3 -I tools/verdict.py live CANDIDATE`.

## What each port showed (from `live/ARCH/vm-shared2/boot.log.gz`)

### x86_64

```
VS2_L1 child=10014 before=-1/-1 rounds=1 holes=fffff child_o1=-1 child_o2=-1 parent_o1=-1 parent_o2=-1
VS2_L2 child=10015 id=21 held_across=1 before_gate=-1 seen=-1 seeded=-1
VS2_L3 child=10015 id=22 held_across=1 overlay=1/1/-1/-1 wrote=-1 file=-1 buffer=-1 look=f1111
VS2_L4 child=10014 names_excluded=0 names_lost=0 sendable=22 excluded=0 ordinary=2 other=20 lost=0 given_back=22
VS2_L5_REGION queued=1 code=7 refused=1 parent_exact=1 drained=-1 then_empty=1 retried=1
VS2_L5_CAPABILITY sent=1 refused=1 arrived=1 then_empty=1 usable=1 seen=-1 dropped=1 retried=1
VS2_FORK_RAW ret0=0 ret1=0 ret2=0 err=7 epoch=2
VS2_L6 running=1 forks=6 good=6 cycles=14 bad=0 idle=1 rounds=1
VS2_L7 id=112 completed=1 seen=-1 then_forks=1
VS2_L8_PARENT q=10012 g=10013 known=1 accepted=1 q_buffer=-1 held_at_exit=1 g_holes=fff reaped=1 gate=1 dropped=2 bystander=-1 reuse=1 g_reaped=1 released=1
VS2_L8_CHILD accepted=1 exited=1 held=1 quiet=-1 completed=1 seen=-1
VS2_L9 child=10034 va=0x3a101000 accepted=1 told=1 died=1 silent=1 quiet=-1 completed=1 seen=-1 rounds=1
VS2_DONE ok=1 failed=0
```

### aarch64

```
VS2_L1 child=10014 before=-1/-1 rounds=1 holes=fffff child_o1=-1 child_o2=-1 parent_o1=-1 parent_o2=-1
VS2_L2 child=10015 id=21 held_across=1 before_gate=-1 seen=-1 seeded=-1
VS2_L3 child=10015 id=22 held_across=1 overlay=1/1/-1/-1 wrote=-1 file=-1 buffer=-1 look=f1111
VS2_L4 child=10014 names_excluded=0 names_lost=0 sendable=22 excluded=0 ordinary=2 other=20 lost=0 given_back=22
VS2_L5_REGION queued=1 code=7 refused=1 parent_exact=1 drained=-1 then_empty=1 retried=1
VS2_L5_CAPABILITY sent=1 refused=1 arrived=1 then_empty=1 usable=1 seen=-1 dropped=1 retried=1
VS2_FORK_RAW ret0=7 ret1=0 ret2=0 err=0 epoch=2
VS2_L6 running=1 forks=6 good=6 cycles=19 bad=0 idle=1 rounds=1
VS2_L7 id=137 completed=1 seen=-1 then_forks=1
VS2_L8_PARENT q=10012 g=10013 known=1 accepted=1 q_buffer=-1 held_at_exit=1 g_holes=fff reaped=1 gate=1 dropped=2 bystander=-1 reuse=1 g_reaped=1 released=1
VS2_L8_CHILD accepted=1 exited=1 held=1 quiet=-1 completed=1 seen=-1
VS2_L9 child=10034 va=0x3a101000 accepted=1 told=1 died=1 silent=1 quiet=-1 completed=1 seen=-1 rounds=1
VS2_DONE ok=1 failed=0
```

### riscv64

```
VS2_L1 child=10014 before=-1/-1 rounds=1 holes=fffff child_o1=-1 child_o2=-1 parent_o1=-1 parent_o2=-1
VS2_L2 child=10015 id=21 held_across=1 before_gate=-1 seen=-1 seeded=-1
VS2_L3 child=10015 id=22 held_across=1 overlay=1/1/-1/-1 wrote=-1 file=-1 buffer=-1 look=f1111
VS2_L4 child=10014 names_excluded=0 names_lost=0 sendable=22 excluded=0 ordinary=2 other=20 lost=0 given_back=22
VS2_L5_REGION queued=1 code=7 refused=1 parent_exact=1 drained=-1 then_empty=1 retried=1
VS2_L5_CAPABILITY sent=1 refused=1 arrived=1 then_empty=1 usable=1 seen=-1 dropped=1 retried=1
VS2_FORK_RAW ret0=7 ret1=0 ret2=0 err=0 epoch=2
VS2_L6 running=1 forks=6 good=6 cycles=17 bad=0 idle=1 rounds=1
VS2_L7 id=127 completed=1 seen=-1 then_forks=1
VS2_L8_PARENT q=10012 g=10013 known=1 accepted=1 q_buffer=-1 held_at_exit=1 g_holes=fff reaped=1 gate=1 dropped=2 bystander=-1 reuse=1 g_reaped=1 released=1
VS2_L8_CHILD accepted=1 exited=1 held=1 quiet=-1 completed=1 seen=-1
VS2_L9 child=10034 va=0x3a101000 accepted=1 told=1 died=1 silent=1 quiet=-1 completed=1 seen=-1 rounds=1
VS2_DONE ok=1 failed=0
```

Reading them: `-1` means "no byte differs"; `holes=fffff` means every excluded address was refused by NR 9 in the
child; `ret0=7` (AArch64, RISC-V) and `err=7` (x86_64) are the same refusal, `WouldBlock`.

## Controls, live

Every rule that failed is listed, not only the intended one.

| Port | Control | Intended | Rules that failed |
|---|---|---|---|
| riscv64 | `child_maps` | L2 | CHILD, CORE, DONE, INJECTED, L1, L2, L3, L4, L6, L8, L9 |
| riscv64 | `child_cap` | L4 | CHILD, CORE, DONE, L2, L4, L5, L7, L8, LEDGER |
| aarch64 | `child_maps` | L2 | CHILD, DONE, INJECTED, L1, L2, L3, L4, L6, L8, L9 |
| riscv64 | `write_protect` | L1 | CHILD, CORE, DONE, INJECTED, L1, L2, L3, L5, L6, L7, L8, L9 |
| aarch64 | `child_cap` | L4 | CHILD, DONE, L2, L4, L5, L6, L7, L8, LEDGER |
| x86_64 | `child_maps` | L2 | CHILD, DONE, INJECTED, L1, L2, L3, L4, L6, L8, L9 |
| riscv64 | `run_head` | L1 | CHILD, CORE, DONE, INJECTED, L1, L2, L3, L5, L6, L7, L8, L9 |
| x86_64 | `child_cap` | L4 | CHILD, DONE, L2, L4, L5, L7, L8, LEDGER |
| aarch64 | `write_protect` | L1 | CHILD, CORE, DONE, INJECTED, L1, L2, L3, L5, L6, L7, L8, L9 |
| riscv64 | `no_queue_check` | L5 | CORE, DONE, INJECTED, L5, L6, LEDGER, RETURN |
| x86_64 | `write_protect` | L1 | CHILD, DONE, INJECTED, L1, L2, L3, L5, L6, L7, L8, L9 |
| x86_64 | `run_head` | L1 | CHILD, DONE, INJECTED, L1, L2, L3, L5, L6, L7, L8, L9 |
| riscv64 | `bare_cap` | L5 | CORE, DONE, INJECTED, L5, RETURN |
| aarch64 | `run_head` | L1 | CHILD, CORE, DONE, INJECTED, L1, L2, L3, L5, L6, L7, L8, L9 |
| x86_64 | `no_queue_check` | L5 | DONE, INJECTED, L5, L6, LEDGER, RETURN |
| aarch64 | `no_queue_check` | L5 | CORE, DONE, INJECTED, L5, LEDGER, RETURN |
| x86_64 | `bare_cap` | L5 | DONE, INJECTED, L5, RETURN |
| aarch64 | `bare_cap` | L5 | DONE, INJECTED, L5, RETURN |
| riscv64 | `decode` | RETURN | CHILD, CORE, DONE, INJECTED, L5, L6, L7, L8, L9, LEDGER, RETURN |
| aarch64 | `decode` | RETURN | CHILD, CORE, DONE, INJECTED, L5, L6, L7, L8, L9, LEDGER, RETURN |
