#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# VM-COPYOUT3 — the LIVE witness of deliveries into a receiver that sleeps, per architecture, with
# two CPUs. Nine receives sleep, seven of them while a fork takes both pages of their output. Then
# another thread sends, calls or replies: init, a child process of init, or init's second thread.
# The ninth receiver's process has no free capability slot when a grant comes for it: the message is
# queued, the receiver is woken for it once, and its next receive has it.
# scripts/grade-vm-copyout3-witness.py says what each of them owes.
#
# Usage: scripts/qemu-vm-copyout3-witness-smoke.sh [x86_64|aarch64|riscv64] [smp]
#
# The set-up, the kernel half and the boot are VM-SHARED2's, whose script this runs; the cases of
# that witness are not in this image, and this one's are not in that. EXPECT_RULE as there.
set -uo pipefail
WITNESS=vm-copyout3-witness exec "$(dirname "$0")/qemu-vm-shared2-witness-smoke.sh" "$@"
