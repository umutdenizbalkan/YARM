<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# VM-COPYOUT1: findings

Base `8354ec96ddf03393e600ee6582ac3b8f6f07b7e8`. The design, the all-or-nothing argument, the costs and the limits are
in `doc/KERNEL_UNLOCKING.md` ("VM-COPYOUT1") on the work branch.

## 1. The cause

Both NR 18 routes asked "is this page writable in the page table?". After a fork the answer is no for all of a process's
private memory until each page is stored to. The caller's right to write is kept in the address space's copy-on-write
set, which only the page-fault route consulted. The proof is one call into a page nobody touched since the fork
(`baseline/README.md`). It needs no second CPU and no race.

Two situations have to be told apart:

- *ordinary*: the fork is over. The witness makes the call alone, and in the child. The base always refuses it.
- *concurrent*: a sibling calls while the fork runs. Here the base refused, or gave the child a torn answer, or
  succeeded, depending on the moment. The witness forces two of those moments.

## 2. More than the refusal

Letting NR 18 use the page-fault route's copy exposed three faults of that route's own and one of the installers. The
table in the record lists them. Each has a test that fails on the base or a control that brings it back.

## 3. The clock helper of the old witness

It repeated a refused reading up to 2,000 times. It is gone. In the development boots the same place now shows private
copies made for ordinary readings of the L6 sibling and no refusal (`dev/*/boot.log.gz`, `VS2_CLOCK_COPY` with an
address outside the CLOCK pages).

## 4. Hosted and real memory

In hosted tests user bytes are kept per address space and frame, there is no page table for the hardware and other CPUs
do not answer. So hosted tests can prove which frame is mapped, what is marked, what is counted, which bytes each address
space reads and what happens when an answer is missing. They cannot prove that two processes physically stop sharing a
page. The live witness does that: the child reads its bytes through its own mapping, after the parent's call.

Only hosted: resource exhaustion, a missing acknowledgement, rollback overlap, unmap and remap overlap, sibling stores,
the page-fault route being overtaken, and every memory-ownership control.

## 5. Still open

The limits listed at the end of the record, and the receive rows of `INVENTORY.md`.
