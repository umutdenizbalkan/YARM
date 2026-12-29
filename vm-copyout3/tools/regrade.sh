#!/bin/bash
# regrade.sh ARCH TREE BOOTLOG OUT : the settlement smoke, unchanged, on an archived boot. It builds TREE's image; in place of QEMU a stand-in
# prints BOOTLOG. Every rule of the core smoke and of the grader runs. A line that a smoke prints as failed but does not exit on is counted.
set -u
A=$1; TREE=$2; LOG=$3; OUT=$4; [ -e "$OUT" ] && exit 1; mkdir -p "$OUT.bin"
printf '#!/bin/bash\ncase "$*" in *-kernel*) exec cat %q;; esac\nexec /usr/bin/qemu-system-%s "$@"\n' "$LOG" $A >"$OUT.bin/qemu-system-$A"; chmod +x "$OUT.bin/qemu-system-$A"
cd "$TREE" || exit 1; unset CARGO_TARGET_DIR; k0=$(dmesg | grep -c 'Killed process')
PATH="$OUT.bin:$PATH" LOGDIR="$OUT" TIMEOUT_SECS=900 scripts/qemu-vfs-perf-smoke.sh $A 2 sync-settle >"$OUT.runner" 2>&1; rc=$?
mv "$OUT.runner" "$OUT/runner.txt"; sha256sum build-$A/*.elf build-$A/*.bin build-$A/*.cpio >"$OUT/images.sha256" 2>/dev/null
grep -a '^\[fail\]\|^\[error\]\|STOP-SHIP\|^RISCV_WORKLOAD\|^\[ok\] qemu-' "$OUT/core-smoke.log" | cut -c1-400 >"$OUT/core-smoke-lines.txt"
same=$(cmp -s "$LOG" "$OUT/boot.log" && echo yes || echo no); rm -rf "$OUT"/{smoke,core-smoke,boot}.log "$OUT"/*norm.log "$OUT.bin"
echo "REGRADE arch=$A head=$(git rev-parse HEAD) rc=$rc core_rc=$(cat "$OUT/core-smoke.rc") failed_lines=$(grep -c '^\[fail\]\|^\[error\]\|STOP-SHIP' "$OUT/core-smoke-lines.txt") same_log=$same killed_for_memory=$(( $(dmesg | grep -c 'Killed process')-k0 )) :: $(tail -1 "$OUT/runner.txt")" | tee "$OUT/result.txt"
