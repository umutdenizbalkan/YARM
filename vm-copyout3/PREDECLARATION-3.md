<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# A grader that my change broke, and a verdict that did not see it

Both repeated boots passed, and `verdict.py` said `result=ok` (`results/second-verdict/`). **That verdict is withdrawn.** The RISC-V core smoke inside the settlement step had printed
659 failures of the workload census, one for each queued-style CALL delivered to a sleeping receiver. The smoke is not strict there: it prints them and exits 0. The
wrapper grades the exit code, and so did my tool. The qualified run of IPC-SEAL2 has none.

**Cause.** The census looked for the execution of a reply capability *after* `IPCCALL_DELIVER_SPLIT_OK`. The base printed that line, then delivered. The candidate delivers, then prints it.
Every one of the 659 records has exactly one execution, before its line. The delivery is right; the regression gate had not been brought along, and that is a defect of my change.

**New candidate `551b337d06f6eebf8795220d09e308248dd940eb`** = `b623e0fb` and one commit in two grader files. The rule is now: one execution for the record's incarnation in the whole boot. It
counts what the old rule passed over, an execution before the call. The new rule passes on today's boot and on the qualified one with the old order; it refuses today's with an execution doubled, removed, or of another generation.

**Carried from `b623e0fb`:** every boot and hosted result. No file under `src/`, `crates/` or any build input differs, so the images are the same; `images.sha256` below must agree with the boots'.

**Run now**
| Check | Expected |
|---|---|
| CI, both workflows, on `551b337d` | every job passes |
| `tools/regrade.sh`, the whole settlement smoke on the archived boot of each port | rc=0, core rc=0, **no failed line**, the same log, the same images, nothing killed for memory |
| the census of every other RISC-V boot of the run that has one, by `scripts/riscv64-census-replay.sh` | same result as in the boot, no failure |
| `verdict.py` with these results as conditions | no failure |

Looked at besides: every other step's output for failure lines that no exit code shows. Those found (RISC-V and AArch64 `park`, the quiet ring boots, ELF layout notes) are the same in the qualified run of VM-COPYOUT2A or are excluded by the script itself.
Stop rules as before: a failure here leaves dev at the base.
