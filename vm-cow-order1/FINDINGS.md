<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Findings

| Concern | Disposition |
|---|---|
| **A.** A store fault copies a page while another CPU can still write to it | **Reproduced and repaired.** Hosted on the base, and live with three CPUs on x86_64 with the repair taken out. Excluded on AArch64 for the old translation, by the clone's own broadcast |
| **A, second part.** A fault installs an old copy after the page was writable and protected again | **Reproduced (hosted, base) and repaired**, every port |
| **B.** A failed fork's rollback gives the parent write access to a page that another fork's child shares | **Reproduced and repaired.** Hosted on the base, and live with the repair taken out |
| **B, second part.** A fork publishes its child while a CPU can still write a page that an earlier, unfinished fork protected | **Reproduced (hosted, base) and repaired** |
| *Found on the way:* rollback changes a private copy or a new mapping at the address | reproduced (hosted, base) and repaired |
| *Found on the way:* a mark outlives its page when NR 13 maps the address again | reproduced (hosted, base) and repaired |
| *Found on the way:* a sibling's overtaken copy makes a fork fail with `InvalidCapability` | met by CI, forced in a hosted test, repaired |
| *Found on the way:* two requesters at one x86_64 TLB mailbox with three or more CPUs | read from the source, repaired, **not reproduced** |

## What the base does (hosted, forced order, production code)

| Test | Assertion that fails on `cffc1446` |
|---|---|
| `a_store_through_an_old_translation_is_in_the_private_copy` | "BeforeInstall: the sibling's completed store was lost" |
| `a_fault_does_not_install_a_copy_older_than_a_second_protection` | "BeforeInstall: an older copy replaced the page" |
| `a_forks_child_stays_private_when_an_overlapping_fork_fails` | "frame 0x10180000 is writable and shared" |
| `a_child_is_not_published_while_a_page_it_inherits_can_be_written` | "B's child is published and CPU 1 can still write its pages" |
| `a_rollback_leaves_a_page_that_is_no_longer_the_forks_alone` | "the page is not A's" |
| `a_page_mapped_where_a_shared_one_was_is_not_copy_on_write` | "the mark belonged to the page before" |

## Live, with one repair taken out

| Control | CPUs | What happened |
|---|---|---|
| `no_fence` | 3 | the third thread's store needed no fault, was missing from its own process (`lost=1024`) and was in the child (`child_saw=1024`) |
| `undo_shared` | 2 | after init's fork failed, init could write both pages; its stores were in the sibling's child (`child_saw=64`), for the early and the late failure |
| `forks_in_turn` | 2 | nothing overlaps; the grader refuses the run |

## Choices

- *No guard for a whole fork.* A lock or flag for the parent would make faults or forks wait, or need a new refusal. The
  number of the fork and a compare in the rollback are enough.
- *Pages stay copy-on-write after an overlapped failure.* Giving them back would need to know who else shares each frame. One
  extra copy per page is the cost.
- *A missing answer before the copy stops the kernel*, as one after the install already did. The fault has no caller to tell, and
  a CPU that does not answer for the bound of an acknowledgement is broken. Every other outcome of the race runs the instruction again.
