<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# VM-SHARED2 evidence

Evidence for the kernel's fork-excluded MemoryObject and its live proof (`wip/vm-shared2`, base `d772b4da`).
Orphan history: no product code. The design is `doc/VM_SHARED_DESIGN.md` on the product branch.

| File | Contents |
|---|---|
| `vm-shared2/FINDINGS.md` | the three source questions (transfer ordering, refusal decoding, frame ownership) |
| `vm-shared2/AUDIT.md` | every row of the design's §§2.6, 5.1 and 5.4, with the code and the test that covers it |
| `vm-shared2/PREDECLARATION.md` | candidate, inputs, expected outcomes, control matrix and stop rules, pushed before the runs |
| `vm-shared2/RESULTS.md` | outcomes per port, and every rule each control failed |
| `vm-shared2/DELIVERY.md` | what moved on dev, and what was repeated on the delivery commit |
| `vm-shared2/ATTEMPTS.md` | every attempt, failed ones included |
| `vm-shared2/controls/` | the negative controls, one change each |
| `vm-shared2/tools/` | what built, ran and checked it |
| `vm-shared2/dev/` | development boots (incremental builds; not qualification) |
| `vm-shared2/results/`, `vm-shared2/live/` | qualification results and compressed logs |
