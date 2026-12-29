#!/bin/bash
# p.sh TREE FILTER : results and the first failing assertion of each test
/tmp/claude-0/s/419840848925/scratchpad/t.sh $1 $2 >/dev/shm/c3/p.txt 2>&1
grep -E '^error' -A6 /dev/shm/c3/p.txt | head -40
grep -aE '^test .*(ok|FAILED)|^test result' /dev/shm/c3/p.txt | sed 's/kernel::boot::recv_copyout_tests:://' | sort
grep -aE "panicked at" -A3 /dev/shm/c3/p.txt | grep -av "clock_copyout_tests/tests.rs:68\|^join: Any\|^note\|^--\|YARM_\|KERNEL_ST\|^thread 'kernel" | cut -c1-300
