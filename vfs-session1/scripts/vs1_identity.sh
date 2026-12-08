#!/usr/bin/env bash
# VFS-SESSION1 qual-3b identity check: rebuild, at the current checkout (the new candidate), every
# image that qual-3 / qual-3r1 booted and passed, and require the kernel and initramfs (and rootfs
# init, where recorded) to be byte-identical to the hashes those boots recorded. Run from the
# candidate worktree. Images are grouped by (arch, feature list); each group is built once with
# the same build script and BOOTSTRAP_FEATURE_ARGS the smoke used, and compared against every boot
# of that group. W_fd images are excluded (3l changes them; qual-3b boots them afresh).
# Default images (B_core/S_core) are rebuilt exactly as the runner's B_core step and compared
# against the S_core_identity logs.
# Output: one line per (group, boot) compare, a summary line; exit 1 on any mismatch or missing hash.
set -u
S=/tmp/claude-0/-home-user-YARM/e3c47cf0-be59-5ee6-a6fa-73064b3ba043/scratchpad
EV=$S/vs1-evidence
RUNS=${RUNS:-qual-3 qual-3r1}
fail=0; n=0
kfile() { case $1 in x86_64) echo build-x86_64/kernel_boot.elf;; aarch64) echo build-aarch64/yarm-aarch64.bin;; riscv64) echo build-riscv64/yarm-riscv64.bin;; esac; }
declare -A groups
for r in $RUNS; do
  for b in "$EV"/$r/*/artifact-binding.txt; do
    d=$(dirname "$b"); name=$(basename "$d")
    [[ "$name" == W_fd_* ]] && continue
    line=$(grep -m1 '^ARTIFACT_BINDING' "$b")
    arch=$(sed -E 's/.* arch=([^ ]+).*/\1/' <<<"$line")
    feats=$(sed -E 's/.* kernel_features=([^ ]+).*/\1/' <<<"$line")
    groups["$arch|$feats"]+="$r/$name "
  done
done
for key in $(printf '%s\n' "${!groups[@]}" | sort); do
  arch=${key%%|*}; feats=${key#*|}
  echo "--- build arch=$arch features=$feats boots: ${groups[$key]}"
  if ! env -u CARGO_TARGET_DIR BOOTSTRAP_FEATURE_ARGS="--no-default-features --features $feats" \
       scripts/build-qemu-$arch-artifacts.sh > "$EV/qual-3b/identity-build-$arch-${feats//,/+}.log" 2>&1; then
    echo "FAIL build arch=$arch features=$feats"; fail=1; continue
  fi
  k=$(sha256sum "$(kfile $arch)" | cut -c1-64)
  i=$(sha256sum build-$arch/initramfs-core.cpio | cut -c1-64)
  ri=$( [[ -f build-$arch/rootfs/init ]] && sha256sum build-$arch/rootfs/init | cut -c1-64 )
  for bd in ${groups[$key]}; do
    n=$((n+1))
    line=$(grep -m1 '^ARTIFACT_BINDING' "$EV/$bd/artifact-binding.txt")
    rk=$(sed -E 's/.* kernel_sha256=([0-9a-f]+).*/\1/' <<<"$line")
    rinit=$(sed -E 's/.* initramfs_sha256=([0-9a-f]+).*/\1/' <<<"$line")
    rroot=$(grep -E ' build-[a-z0-9_]+/rootfs/init$' "$EV/$bd/sha256.txt" 2>/dev/null | cut -c1-64)
    ok=1
    [[ "$rk" == "$k" ]] || ok=0
    [[ "$rinit" == "$i" ]] || ok=0
    [[ -z "$rroot" || "$rroot" == "$ri" ]] || ok=0
    echo "$([[ $ok == 1 ]] && echo SAME || echo DIFF) $bd kernel=$k/$rk initramfs=$i/$rinit${rroot:+ rootfs_init=$ri/$rroot}"
    [[ $ok == 1 ]] || fail=1
  done
done
# default images
for arch in riscv64 aarch64 x86_64; do
  if [[ $arch == x86_64 ]]; then
    env -u CARGO_TARGET_DIR ARTIFACTS_STRICT=1 BOOTSTRAP_FEATURE_ARGS="--no-default-features --features timer-contract-witness" \
      scripts/build-qemu-$arch-artifacts.sh > "$EV/qual-3b/identity-build-$arch-default.log" 2>&1 || { echo "FAIL build default $arch"; fail=1; continue; }
  else
    env -u CARGO_TARGET_DIR scripts/build-qemu-$arch-artifacts.sh > "$EV/qual-3b/identity-build-$arch-default.log" 2>&1 || { echo "FAIL build default $arch"; fail=1; continue; }
  fi
  for f in "$(kfile $arch)" build-$arch/initramfs-core.cpio; do
    n=$((n+1))
    rec=$(grep -E " $f\$" "$EV/qual-3/S_core_identity_$arch.log" | cut -c1-64)
    now=$(sha256sum "$f" | cut -c1-64)
    echo "$([[ -n "$rec" && "$rec" == "$now" ]] && echo SAME || echo DIFF) qual-3/S_core_$arch $f now=$now recorded=${rec:-none}"
    [[ -n "$rec" && "$rec" == "$now" ]] || fail=1
  done
done
echo "IDENTITY compares=$n result=$([[ $fail == 0 ]] && echo ok || echo fail)"
exit $fail
