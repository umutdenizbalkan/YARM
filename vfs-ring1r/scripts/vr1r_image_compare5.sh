#!/usr/bin/env bash
# VFS-RING1 recovery qual-5, phase B — the carry-forward comparison (qual-2's script, with the
# unrelated settle control added). For each live step of a reference run (REF, qual-4 on
# 6f9cbf96) and each port, rebuild that step's images at the new
# candidate C exactly as the step built them (same build script, same BOOTSTRAP_FEATURE_ARGS, same
# environment, same worktree path), and compare the kernel and initramfs SHA-256 with the hashes
# the step itself recorded (artifact-binding.txt and sha256.txt, which must agree; for the core
# image, S_core_identity_<arch>.log). Builds only; nothing boots. One build per distinct
# (port, feature set); every step is compared individually. A step's features are cross-checked
# against what its binding says the booted image was built with.
#
# Output: one line per (step, port) in $OUT/compare.tsv:
#   step  port  features  ref_kernel  new_kernel  ref_initramfs  new_initramfs  verdict
# verdict IDENTICAL (both hashes equal), CHANGED (either differs), NO_REFERENCE (the step left no
# complete binding), FEATURE_MISMATCH (the reconstructed feature set is not the bound one), or
# BUILD_FAILED. Only IDENTICAL can support a carry-forward; the other conditions (step passed,
# grader / runner / inputs / boot arguments unchanged) are checked separately and recorded.
set -u
C=${C:?candidate}
REF=${REF:?reference run directory}
OUT=${OUT:?output directory}
ARCHS=${ARCHS:-x86_64 aarch64 riscv64}
W=/tmp/claude-0/s/237139476283/scratchpad/vr1r-q
mkdir -p "$OUT/builds"
TSV=$OUT/compare.tsv
git -C $W checkout -q --detach "$C" || { echo "cannot check out $C"; exit 1; }
[[ "$(git -C $W status --porcelain | grep -v '^?? doc/YARM_' | wc -l)" == 0 ]] || { echo "worktree not clean"; exit 1; }
echo "compare C=$(git -C $W rev-parse HEAD) tree=$(git -C $W rev-parse HEAD^{tree}) REF=$REF start $(date -u +%FT%TZ) script=$(sha256sum "$0" | cut -c1-16)" > "$OUT/compare.log"
printf 'step\tport\tfeatures\tref_kernel\tnew_kernel\tref_initramfs\tnew_initramfs\tverdict\n' > "$TSV"

sorted() { tr ',' '\n' <<<"$1" | grep -v '^$' | sort | paste -sd, -; }
field() { grep -a -o -E "(^| )$2=[^ ]*" "$1" 2>/dev/null | head -1 | sed -E "s/^ ?$2=//"; }

# The FEATURES each step passes (from the smoke scripts' profile tables at C; the strict x86_64
# addition of timer-contract-witness included). "default" is the core image (B_core).
features_for() {  # step-stem port
  local f
  case $1 in
    R1_quiet|R3_quiet) f=vfs-perf-witness,vfs-ring-witness,console-quiet ;;
    R2_verbose) f=vfs-perf-witness,vfs-ring-witness ;;
    N_nc-ring-lost-wake) f=vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-ring-nc-lost-wake ;;
    N_nc-ring-drop-cqe) f=vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-ring-nc-drop-cqe ;;
    N_nc-ring-dup-cqe) f=vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-ring-nc-dup-cqe ;;
    N_nc-ring-bell-per-op) f=vfs-perf-witness,vfs-ring-witness,console-quiet,vfs-ring-nc-bell-per-op ;;
    P1_quiet) f=vfs-perf-witness,console-quiet ;;
    P2_verbose) f=vfs-perf-witness ;;
    T_settle) f=vfs-perf-witness,nr6-settle-witness ;;
    N_nc-sync-settle-refuse) f=vfs-perf-witness,nr6-settle-witness,nc-nr6-waiter-refuse ;;
    N_nc-sync-settle-unrelated) f=vfs-perf-witness,nr6-settle-witness,nc-nr6-settle-unrelated ;;
    W_st1) f=storage-transport-witness ;;
    W_life) f=vfs-lifetime-witness,vfs-request-trace ;;
    W_fd) f=cap-gen-witness,vfs-correct-witness,vfs-fd-witness,vfs-request-trace ;;
    W_1b) f=cap-gen-witness,vfs-correct-witness,vfs-mount-witness,vfs-request-trace ;;
    S_core) echo default; return ;;
  esac
  [[ $2 == x86_64 ]] && f="$f,timer-contract-witness"
  echo "$f"
}

declare -A BUILT_K BUILT_I
build() {  # port features -> sets NK NI (empty on failure)
  local t=$1 f=$2 key="$1|$(sorted "$2")" K I log
  if [[ -n "${BUILT_K[$key]+x}" ]]; then NK=${BUILT_K[$key]}; NI=${BUILT_I[$key]}; return; fi
  case $t in
    x86_64) K=build-x86_64/kernel_boot.elf ;;
    aarch64) K=build-aarch64/yarm-aarch64.bin ;;
    riscv64) K=build-riscv64/yarm-riscv64.bin ;;
  esac
  I=build-$t/initramfs-core.cpio
  log="$OUT/builds/$t.$(sorted "$f" | tr ',' '+').log"
  local rc
  if [[ $f == default ]]; then
    if [[ $t == x86_64 ]]; then
      ( cd $W && env -u CARGO_TARGET_DIR ARTIFACTS_STRICT=1 BOOTSTRAP_FEATURE_ARGS="--no-default-features --features timer-contract-witness" scripts/build-qemu-$t-artifacts.sh ) > "$log" 2>&1; rc=$?
    else
      ( cd $W && env -u CARGO_TARGET_DIR scripts/build-qemu-$t-artifacts.sh ) > "$log" 2>&1; rc=$?
    fi
  else
    ( cd $W && env -u CARGO_TARGET_DIR QEMU_SMOKE_STRICT=1 BOOTSTRAP_FEATURE_ARGS="--no-default-features --features $f" scripts/build-qemu-$t-artifacts.sh ) > "$log" 2>&1; rc=$?
  fi
  if [[ $rc == 0 ]]; then
    NK=$(sha256sum $W/$K | cut -c1-64); NI=$(sha256sum $W/$I | cut -c1-64)
  else NK=; NI=; fi
  echo "build port=$t features=$f rc=$rc kernel=$NK initramfs=$NI log=$(basename "$log")" >> "$OUT/compare.log"
  BUILT_K[$key]=$NK; BUILT_I[$key]=$NI
}

for t in $ARCHS; do
  for s in S_core R1_quiet R2_verbose R3_quiet N_nc-ring-lost-wake N_nc-ring-drop-cqe N_nc-ring-dup-cqe N_nc-ring-bell-per-op P1_quiet P2_verbose T_settle N_nc-sync-settle-refuse N_nc-sync-settle-unrelated W_st1 W_life W_fd W_1b; do
    f=$(features_for $s $t)
    rk=; ri=; verdict=
    if [[ $s == S_core ]]; then
      idl=$REF/S_core_identity_$t.log
      rk=$(grep -E ' build-[a-z0-9_]+/(kernel_boot\.elf|yarm-[a-z0-9]+\.bin)$' "$idl" 2>/dev/null | cut -c1-64)
      ri=$(grep -E ' build-[a-z0-9_]+/initramfs-core\.cpio$' "$idl" 2>/dev/null | cut -c1-64)
    else
      d=$REF/${s}_$t
      b=$d/artifact-binding.txt
      rk=$(field "$b" kernel_sha256); ri=$(field "$b" initramfs_sha256)
      # the step's own sha256.txt must agree with its binding
      sk=$(grep -E ' build-[a-z0-9_]+/(kernel_boot\.elf|yarm-[a-z0-9]+\.bin)$' "$d/sha256.txt" 2>/dev/null | cut -c1-64)
      si=$(grep -E ' build-[a-z0-9_]+/initramfs-core\.cpio$' "$d/sha256.txt" 2>/dev/null | cut -c1-64)
      [[ -n $rk && $rk == "$sk" && $ri == "$si" ]] || { verdict=NO_REFERENCE; }
      bf=$(field "$b" kernel_features)
      if [[ -z $verdict && "$(sorted "$bf")" != "$(sorted "$f")" ]]; then verdict=FEATURE_MISMATCH; fi
    fi
    [[ -z $rk || -z $ri ]] && verdict=NO_REFERENCE
    if [[ -z $verdict ]]; then
      build $t "$f"
      if [[ -z $NK ]]; then verdict=BUILD_FAILED
      elif [[ $NK == "$rk" && $NI == "$ri" ]]; then verdict=IDENTICAL
      else verdict=CHANGED; fi
    else NK=; NI=; fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$s" "$t" "$f" "${rk:--}" "${NK:--}" "${ri:--}" "${NI:--}" "$verdict" >> "$TSV"
  done
done
echo "compare done $(date -u +%FT%TZ)" >> "$OUT/compare.log"
awk -F'\t' 'NR>1{n[$8]++} END{for(v in n) printf "%s=%d ", v, n[v]; print ""}' "$TSV" | tee -a "$OUT/compare.log"
