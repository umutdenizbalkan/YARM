#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
# replay.sh PINNED_EXPORT : both graders over the four original boots and the three live controls of
# VM-COW-ORDER1 (wip/vm-cow-order1-evidence at b992b44f). Read only.
D=$(cd "$(dirname "$0")" && pwd); P=$1/vm-cow-order1; T=$(mktemp -d)
run(){ gzip -dc "$P/$1/boot.log.gz" | tr -d '\r' >$T/log; echo "INPUT $1 sha256=$(sha256sum <$P/$1/boot.log.gz | cut -c1-64)"
  for g in before after; do python3 -I $D/grader-$g.py --arch $2 --smp $3 --core-rc 0 $T/log >$T/out; echo "  $g rc=$? $(grep VM_SHARED2_GRADE $T/out)"; [ "$g" = after ] && grep '^\[fail\]' $T/out | cut -c1-260 | sed 's/^/    /'; done; }
run live/x86_64/vm-shared2 x86_64 2; run live/x86_64/vm-shared2-smp3 x86_64 3; run live/aarch64/vm-shared2 aarch64 2; run live/riscv64/vm-shared2 riscv64 2
for c in x86_64-smp3-no_fence x86_64-smp2-undo_shared x86_64-smp2-forks_in_turn; do n=${c#x86_64-smp}; run controls-results/controls/$c x86_64 ${n%%-*}; done
rm -r $T
