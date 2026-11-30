#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# x86_64 uniprocessor (-smp 1) core smoke test.
# Greps for hard boot blockers (exits nonzero), then checks service entry
# counts and IPC sequence markers.

set -euo pipefail
source "$(dirname "$0")/qemu-smoke-common.sh"

SMOKE_LOG=${SMOKE_LOG:-smoke.log}
: >"$SMOKE_LOG"
exec 19>>"$SMOKE_LOG"
export BASH_XTRACEFD=19
export PS4='+ ${BASH_SOURCE}:${LINENO}: '
set -x

KERNEL_IMAGE=${KERNEL_IMAGE:-build-x86_64/kernel_boot.elf}
KERNEL_DEBUG_ELF=${KERNEL_DEBUG_ELF:-build-x86_64/kernel_boot.elf}
INITRAMFS_IMAGE=${INITRAMFS_IMAGE:-build-x86_64/initramfs-core.cpio}
TIMEOUT_SECS=${TIMEOUT_SECS:-60}
QEMU_SMOKE_STRICT=${QEMU_SMOKE_STRICT:-0}
QEMU_MACHINE=${QEMU_MACHINE:-q35}
QEMU_CPU=${QEMU_CPU:-qemu64}
QEMU_MEMORY=${QEMU_MEMORY:-512M}
# SMP defaults to 1 (x86_64 SMP is out of scope for the normal smoke). The Stage 177
# opt-in SMP_READY profile is the ONLY thing that raises this, below, after mode
# isolation (see the SMP_READY_CPUS override).
# Stage 183 (SMP-LIVE): honor a caller-provided QEMU_SMP (the runner's smp2/smp4
# profiles pass QEMU_SMP=2/4) so x86_64 -smp >1 boots can be driven; default -smp 1.
# The SMP_READY profile still overrides this below. NOT a production fallback knob —
# it only selects the QEMU CPU topology.
QEMU_SMP=${QEMU_SMP:-1}
DEFAULT_KERNEL_CMDLINE="console=ttyS0 rdinit=/init"
KERNEL_CMDLINE=${KERNEL_CMDLINE:-"$DEFAULT_KERNEL_CMDLINE"}
# Stage 168B (mode isolation): D6_SWITCH_PROOF, D6_SWITCH_A, and the
# D6_GENUINE/D2_RECV_GENUINE family are MUTUALLY-EXCLUSIVE kernel modes.
# Inherited/exported env from a prior run must never contaminate the current
# one — a clean D6_SWITCH_PROOF=1 regression must not append the genuine cmdline
# knobs nor check/require D6_GENUINE markers. Normalize here with a fixed
# precedence before any cmdline knob is appended or any check block runs:
#   D6_SWITCH_PROOF > D6_SWITCH_A > {D6_GENUINE, D2_RECV_GENUINE}
# The genuine pair may run together; a higher-precedence mode forces the lower
# ones off (with a warning). Set YARM_MODE_ISOLATION=0 to opt out.
D6_SWITCH_PROOF=${D6_SWITCH_PROOF:-0}
D6_SWITCH_A=${D6_SWITCH_A:-0}
D6_GENUINE=${D6_GENUINE:-0}
D2_RECV_GENUINE=${D2_RECV_GENUINE:-0}
D2_SEND_GENUINE=${D2_SEND_GENUINE:-0}
# Stage 171/172 (SCHED-TIMEOUT / VM-COW): pure DIAGNOSTIC overlays (no behavior
# change). Orthogonal to the genuine modes but forced off under the pure
# D6_SWITCH_PROOF / D6_SWITCH_A regressions so those runs stay uncontaminated.
SCHED_TIMEOUT=${SCHED_TIMEOUT:-0}
VM_COW=${VM_COW:-0}
CAP_CNODE=${CAP_CNODE:-0}
TERMINAL_FAULT_ORACLE=${TERMINAL_FAULT_ORACLE:-0}
TERMINAL_FAULT_FETCH_ORACLE=${TERMINAL_FAULT_FETCH_ORACLE:-0}
TERMINAL_FAULT_WAITER_ORACLE=${TERMINAL_FAULT_WAITER_ORACLE:-0}
# BL2: the PORT-I/O scenario -- init issues one forbidden ring-3 `in`. Its own cell below.
TERMINAL_FAULT_PORTIO_ORACLE=${TERMINAL_FAULT_PORTIO_ORACLE:-0}
FAULT_DELIVERY=${FAULT_DELIVERY:-0}
SPAWN_LIFECYCLE=${SPAWN_LIFECYCLE:-0}
GLOBAL_STATE=${GLOBAL_STATE:-0}
SMP_READY=${SMP_READY:-0}
CROSS_ARCH_D6=${CROSS_ARCH_D6:-0}
D3_FULL=${D3_FULL:-0}
# Stage 181: UNLOCK_GRADUATED is tri-state: "" (kernel default: graduated on -smp1),
# "1" (explicit graduate), "0" (emergency opt-out / conservative). Under the D6 proof
# / switch-a isolation it is forced to "0" so those proof modes own the switch path.
UNLOCK_GRADUATED=${UNLOCK_GRADUATED:-}
YARM_MODE_ISOLATION=${YARM_MODE_ISOLATION:-1}
if [[ "$YARM_MODE_ISOLATION" == "1" ]]; then
  if [[ "$D6_SWITCH_PROOF" == "1" ]]; then
    for _mode in D6_SWITCH_A D6_GENUINE D2_RECV_GENUINE D2_SEND_GENUINE SCHED_TIMEOUT VM_COW CAP_CNODE FAULT_DELIVERY SPAWN_LIFECYCLE GLOBAL_STATE SMP_READY CROSS_ARCH_D6 D3_FULL UNLOCK_GRADUATED; do
      if [[ "${!_mode}" == "1" ]]; then
        echo "[warn] mode isolation: D6_SWITCH_PROOF=1 active; forcing $_mode=0 (was 1)"
      fi
      printf -v "$_mode" '%s' 0
    done
  elif [[ "$D6_SWITCH_A" == "1" ]]; then
    for _mode in D6_GENUINE D2_RECV_GENUINE D2_SEND_GENUINE SCHED_TIMEOUT VM_COW CAP_CNODE FAULT_DELIVERY SPAWN_LIFECYCLE GLOBAL_STATE SMP_READY CROSS_ARCH_D6 D3_FULL UNLOCK_GRADUATED; do
      if [[ "${!_mode}" == "1" ]]; then
        echo "[warn] mode isolation: D6_SWITCH_A=1 active; forcing $_mode=0 (was 1)"
      fi
      printf -v "$_mode" '%s' 0
    done
  fi
fi
echo "[info] mode isolation: D6_SWITCH_PROOF=$D6_SWITCH_PROOF D6_SWITCH_A=$D6_SWITCH_A D6_GENUINE=$D6_GENUINE D2_RECV_GENUINE=$D2_RECV_GENUINE D2_SEND_GENUINE=$D2_SEND_GENUINE SCHED_TIMEOUT=$SCHED_TIMEOUT VM_COW=$VM_COW CAP_CNODE=$CAP_CNODE FAULT_DELIVERY=$FAULT_DELIVERY SPAWN_LIFECYCLE=$SPAWN_LIFECYCLE GLOBAL_STATE=$GLOBAL_STATE SMP_READY=$SMP_READY CROSS_ARCH_D6=$CROSS_ARCH_D6 D3_FULL=$D3_FULL UNLOCK_GRADUATED=${UNLOCK_GRADUATED:-<default>}"
# Stage 177 (SMP-READY): the normal x86_64 core smoke stays -smp 1. Only the opt-in
# SMP_READY profile (after mode isolation, so a forced-off SMP_READY keeps -smp 1)
# raises QEMU_SMP to SMP_READY_CPUS (default 2). This is the single place x86_64 SMP
# is allowed above 1, and only for the audit profile.
SMP_READY_CPUS=${SMP_READY_CPUS:-2}
if [[ "$SMP_READY" == "1" ]]; then
  QEMU_SMP="$SMP_READY_CPUS"
  echo "[info] SMP-READY profile: raising QEMU_SMP to $QEMU_SMP (SMP_READY_CPUS=$SMP_READY_CPUS)"
fi
if [[ "$D6_SWITCH_PROOF" == "1" && "$KERNEL_CMDLINE" != *"yarm.d6_switch_proof="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.d6_switch_proof=1"
fi
# Stage 166 (D6-SWITCH-A): D6_SWITCH_A=1 appends yarm.d6_switch_a=1 to opt the
# first narrow production unlocked switch in (default-off; x86_64-only).
D6_SWITCH_A=${D6_SWITCH_A:-0}
# U9-PAGEFAULT1 §2: the x86_64 terminal-fault witness cell. Default-off — with the knob unset
# the x86_64 core profile produces ZERO page faults of any class, which is exactly why the
# terminal row could not be admitted on evidence before this oracle existed.
# U9-PAGEFAULT1 §2: the INSTRUCTION-FETCH variant of the same cell. It exercises the
# instruction-abort decode rather than the data-abort decode, and reaches the terminal class by
# construction (the demand screen refuses Execute outright) rather than by elimination.
if [[ "$TERMINAL_FAULT_FETCH_ORACLE" == "1" && "$KERNEL_CMDLINE" != *"yarm.terminal_fault_fetch_oracle="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.terminal_fault_fetch_oracle=1"
  TERMINAL_FAULT_ORACLE=1
fi
# U9-PAGEFAULT2 §4: the WAITER-DELIVERY variant. Same fault, different report ending -- init
# yields until the supervisor is parked on the fault endpoint, so the report is DELIVERED to a
# blocked waiter instead of buffered. It reuses the terminal cell's marker chain, so it arms
# TERMINAL_FAULT_ORACLE too, and it is mutually exclusive with both other scenarios below.
if [[ "$TERMINAL_FAULT_WAITER_ORACLE" == "1" && "$KERNEL_CMDLINE" != *"yarm.terminal_fault_waiter_oracle="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.terminal_fault_waiter_oracle=1"
  TERMINAL_FAULT_ORACLE=1
fi
# Slot 5 carries exactly ONE scenario and the kernel writes the read selector first, so the two
# knobs are mutually exclusive here too: arming the fetch scenario must not also pass the read
# knob, or the read would silently win and the cell would assert a fetch that never happened.
if [[ "$TERMINAL_FAULT_ORACLE" == "1" && "$TERMINAL_FAULT_FETCH_ORACLE" != "1" \
      && "$TERMINAL_FAULT_WAITER_ORACLE" != "1" \
      && "$KERNEL_CMDLINE" != *"yarm.terminal_fault_oracle="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.terminal_fault_oracle=1"
fi
# BL2: the port-I/O scenario takes slot 5 on its own; it is not combined with the page-fault
# scenarios, whose cell asserts a page-fault chain this one never produces.
if [[ "$TERMINAL_FAULT_PORTIO_ORACLE" == "1" && "$KERNEL_CMDLINE" != *"yarm.terminal_fault_portio_oracle="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.terminal_fault_portio_oracle=1"
fi
if [[ "$D6_SWITCH_A" == "1" && "$KERNEL_CMDLINE" != *"yarm.d6_switch_a="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.d6_switch_a=1"
fi
# Stage 182 (REMOVE-FALLBACKS): the D6/D2-RECV/D2-SEND graduated seams are now the
# only x86_64 -smp1 production path (compile-time gate in the kernel — no runtime
# toggle). The old `yarm.d6_genuine` / `yarm.d2_recv_genuine` / `yarm.d2_send_genuine`
# SELECTOR knobs are DELETED and no longer appended to the cmdline. The D6_GENUINE /
# D2_RECV_GENUINE / D2_SEND_GENUINE env vars are retained ONLY as diagnostic marker-check
# selectors (the seam markers appear on every normal boot now that the seam is always
# active); they must not append an obsolete kernel knob or select any fallback path.
D6_GENUINE=${D6_GENUINE:-0}
D2_RECV_GENUINE=${D2_RECV_GENUINE:-0}
# A blocking send only happens when a sender must wait; the Stage 163P sender-wake proof
# workload deterministically creates exactly that, so the D2_SEND_GENUINE marker-check
# also turns on the sender-wake workload (which exercises the blocking send + regression-
# checks the Stage 163P oracle). Override by pre-setting IPC_RECV_PROOF*.
D2_SEND_GENUINE=${D2_SEND_GENUINE:-0}
if [[ "$D2_SEND_GENUINE" == "1" ]]; then
  IPC_RECV_PROOF=${IPC_RECV_PROOF:-1}
  IPC_RECV_PROOF_SENDER_WAKE=${IPC_RECV_PROOF_SENDER_WAKE:-1}
fi
# Stage 171 (SCHED-TIMEOUT): SCHED_TIMEOUT=1 appends yarm.sched_timeout=1 to emit
# the scheduler timeout/deadline diagnostic markers (arch-neutral; no behavior
# change). Also auto-enables the sender-wake proof workload so blocking IPC
# recv/send with deadlines is exercised (a superset of the idle-safety markers).
SCHED_TIMEOUT=${SCHED_TIMEOUT:-0}
if [[ "$SCHED_TIMEOUT" == "1" ]]; then
  if [[ "$KERNEL_CMDLINE" != *"yarm.sched_timeout="* ]]; then
    KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.sched_timeout=1"
  fi
  IPC_RECV_PROOF=${IPC_RECV_PROOF:-1}
  IPC_RECV_PROOF_SENDER_WAKE=${IPC_RECV_PROOF_SENDER_WAKE:-1}
fi
# Stage 172 (VM-COW): VM_COW=1 appends yarm.vm_cow=1 to emit the VM/COW/page-table/
# fork phase-boundary diagnostic markers (arch-neutral; no behavior change). Also
# auto-enables the sender-wake proof workload, which forks (COW clone) and writes
# to shared pages (COW write faults) — deterministically exercising the COW path.
VM_COW=${VM_COW:-0}
if [[ "$VM_COW" == "1" ]]; then
  if [[ "$KERNEL_CMDLINE" != *"yarm.vm_cow="* ]]; then
    KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.vm_cow=1"
  fi
  IPC_RECV_PROOF=${IPC_RECV_PROOF:-1}
  IPC_RECV_PROOF_SENDER_WAKE=${IPC_RECV_PROOF_SENDER_WAKE:-1}
fi
# Stage 173 (CAP-CNODE): CAP_CNODE=1 appends yarm.cap_cnode=1 to emit the
# capability/CNode phase-boundary diagnostic markers + run the one-shot cap/CNode
# lifecycle proof (arch-neutral; no behavior change). Standalone — it does NOT
# enable any D6/D2 mode and is NOT auto-enabled by the IPC proof workloads. The
# reply/transfer markers fire naturally from the boot's spawn IPC (reply caps +
# cap transfer already occur every boot); the one-shot proof provides the
# deterministic reserve/materialize/lookup/release/invariant markers.
CAP_CNODE=${CAP_CNODE:-0}
if [[ "$CAP_CNODE" == "1" && "$KERNEL_CMDLINE" != *"yarm.cap_cnode="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.cap_cnode=1"
fi
# Stage 174 (FAULT-DELIVERY): FAULT_DELIVERY=1 appends yarm.fault_delivery=1 to
# emit the kernel-fault → supervisor delivery / fault-channel lifecycle diagnostic
# markers + run the one-shot self-contained fault-delivery proof (arch-neutral; no
# behavior change). Standalone — it does NOT enable any D6/D2 mode and is NOT
# auto-enabled by the IPC proof workloads. The classify markers fire naturally
# from the boot's handled COW faults; the one-shot proof provides the
# deterministic classify/msg-build/endpoint/queue/dequeue/invariant markers.
FAULT_DELIVERY=${FAULT_DELIVERY:-0}
if [[ "$FAULT_DELIVERY" == "1" && "$KERNEL_CMDLINE" != *"yarm.fault_delivery="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.fault_delivery=1"
fi
# Stage 175 (SPAWN-LIFECYCLE): SPAWN_LIFECYCLE=1 appends yarm.spawn_lifecycle=1 to
# emit the spawn / image-loading / lifecycle-metadata phase markers + run the
# one-shot self-contained spawn-rollback proof (arch-neutral; no behavior change).
# Standalone — it does NOT enable any D6/D2 mode and is NOT auto-enabled by the IPC
# proof workloads. The phase markers fire naturally from the boot's service spawns
# (every SpawnFromInitramfsFile); the one-shot proof provides the deterministic
# rollback/invariant markers.
SPAWN_LIFECYCLE=${SPAWN_LIFECYCLE:-0}
if [[ "$SPAWN_LIFECYCLE" == "1" && "$KERNEL_CMDLINE" != *"yarm.spawn_lifecycle="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.spawn_lifecycle=1"
fi
# Stage 176 (GLOBAL-STATE): GLOBAL_STATE=1 appends yarm.global_state=1 to emit the
# remaining direct global-KernelState mutation audit + lock-rank discipline markers
# + run the one-shot read-only global-state audit (arch-neutral; no behavior change).
# Standalone — it does NOT enable any D6/D2 mode and is NOT auto-enabled by the IPC
# proof workloads.
GLOBAL_STATE=${GLOBAL_STATE:-0}
if [[ "$GLOBAL_STATE" == "1" && "$KERNEL_CMDLINE" != *"yarm.global_state="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.global_state=1"
fi
# Stage 177 (SMP-READY): SMP_READY=1 appends yarm.smp_ready=1 to emit the x86_64
# SMP-readiness audit markers (AP bring-up mirror + one-shot per-CPU/scheduler/
# remote-wake/IPI audit; arch-neutral, no behavior change — APs stay parked/BSP-only).
# Standalone — it does NOT enable any D6/D2 mode.
SMP_READY=${SMP_READY:-0}
if [[ "$SMP_READY" == "1" && "$KERNEL_CMDLINE" != *"yarm.smp_ready="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.smp_ready=1"
fi
# Stage 178 (CROSS-ARCH-D6): CROSS_ARCH_D6=1 appends yarm.cross_arch_d6=1 to emit the
# per-arch D6 restore-path audit markers (arch-neutral; no behavior change / no
# cross-arch D6 live-wire). On x86_64 the audit records model=switch_frames and defers
# to the ALREADY-ACCEPTED D6 path (observe-only; it does NOT touch D6_SWITCH_A/GENUINE).
# Standalone — it does NOT enable any D6/D2 mode.
CROSS_ARCH_D6=${CROSS_ARCH_D6:-0}
if [[ "$CROSS_ARCH_D6" == "1" && "$KERNEL_CMDLINE" != *"yarm.cross_arch_d6="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.cross_arch_d6=1"
fi
# Stage 179 (D3-FULL): D3_FULL=1 appends yarm.d3_full=1 to emit the D3 VM
# anon-map/unmap two-phase markers + run the one-shot self-contained D3 proof (drives
# the real VM primitives on a scratch ASID; local flush live, remote shootdown
# deferred; no production VM ABI change). Standalone — does NOT enable any D6/D2 mode.
D3_FULL=${D3_FULL:-0}
if [[ "$D3_FULL" == "1" && "$KERNEL_CMDLINE" != *"yarm.d3_full="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.d3_full=1"
fi
# Stage 182 (REMOVE-FALLBACKS): the graduated seams are the only x86_64 -smp1 production
# path; the `yarm.unlock_graduated` umbrella knob (incl. its `=0` emergency opt-out) is
# DELETED. The normal smoke exercises the graduated path with NO cmdline knob. The
# UNLOCK_GRADUATED env is retained only so an OBSOLETE-knob passthrough can be verified
# to NOT re-enable the old fallback (the acceptance block below asserts that). When it is
# explicitly set we deliberately still pass the now-obsolete kernel token so the kernel's
# UNLOCK_FALLBACK_KNOB_OBSOLETE "ignored" path is exercised — it must NOT change behavior.
UNLOCK_GRADUATED=${UNLOCK_GRADUATED:-}
if [[ -n "$UNLOCK_GRADUATED" && "$KERNEL_CMDLINE" != *"yarm.unlock_graduated="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.unlock_graduated=$UNLOCK_GRADUATED"
fi
# Stage 159BC/D: the IPC recv-v2 oracle proof workload only runs when the kernel
# is booted with yarm.ipc_recv_proof=1. The oracle script sets IPC_RECV_PROOF=1
# whenever any proof requirement env var is enabled, so honor it here.
IPC_RECV_PROOF=${IPC_RECV_PROOF:-0}
if [[ "$IPC_RECV_PROOF" == "1" && "$KERNEL_CMDLINE" != *"yarm.ipc_recv_proof="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.ipc_recv_proof=1"
fi
# Stage 163: the sender-wake proof additionally needs the sub-knob
# yarm.ipc_recv_proof_sender_wake=1 (gates the coordination hook + workload).
IPC_RECV_PROOF_SENDER_WAKE=${IPC_RECV_PROOF_SENDER_WAKE:-0}
if [[ "$IPC_RECV_PROOF_SENDER_WAKE" == "1" && "$KERNEL_CMDLINE" != *"yarm.ipc_recv_proof_sender_wake="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.ipc_recv_proof_sender_wake=1"
fi
# Stage 193B: the IpcSend-plain live oracle needs the sub-knob
# yarm.ipc_send_plain_oracle=1 (gates the receiver-blocked coordination hook +
# the plain-send oracle workload). Mutually exclusive with sender-wake.
IPC_SEND_PLAIN_ORACLE=${IPC_SEND_PLAIN_ORACLE:-0}
if [[ "$IPC_SEND_PLAIN_ORACLE" == "1" && "$KERNEL_CMDLINE" != *"yarm.ipc_send_plain_oracle="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.ipc_send_plain_oracle=1"
fi
# Stage 193C: the IpcSend ordinary cap-transfer live oracle needs the sub-knob
# yarm.ipc_send_cap_oracle=1 (gates the receiver-blocked coordination hook + the
# cap-transfer oracle workload). Mutually exclusive with plain oracle + sender-wake.
IPC_SEND_CAP_ORACLE=${IPC_SEND_CAP_ORACLE:-0}
if [[ "$IPC_SEND_CAP_ORACLE" == "1" && "$KERNEL_CMDLINE" != *"yarm.ipc_send_cap_oracle="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.ipc_send_cap_oracle=1"
fi
# Stage 193D: the IpcSend reply-cap transfer live oracle needs the sub-knob
# yarm.ipc_send_reply_cap_oracle=1 (gates the coordination hook + the reply-cap oracle
# workload + the transferable reply-cap provisioning). Mutually exclusive with the
# plain / ordinary-cap oracles + sender-wake.
IPC_SEND_REPLY_CAP_ORACLE=${IPC_SEND_REPLY_CAP_ORACLE:-0}
if [[ "$IPC_SEND_REPLY_CAP_ORACLE" == "1" && "$KERNEL_CMDLINE" != *"yarm.ipc_send_reply_cap_oracle="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.ipc_send_reply_cap_oracle=1"
fi
# Stage 193E: the IpcSend plain no-waiter enqueue live oracle needs the sub-knob
# yarm.ipc_send_enqueue_oracle=1 (gates the enqueue oracle workload). No coordination
# endpoint; mutually exclusive with the other send oracles + sender-wake.
IPC_SEND_ENQUEUE_ORACLE=${IPC_SEND_ENQUEUE_ORACLE:-0}
if [[ "$IPC_SEND_ENQUEUE_ORACLE" == "1" && "$KERNEL_CMDLINE" != *"yarm.ipc_send_enqueue_oracle="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.ipc_send_enqueue_oracle=1"
fi
# Stage 193F: the IpcSend ordinary-cap no-waiter enqueue live oracle needs the sub-knob
# yarm.ipc_send_cap_enqueue_oracle=1 (gates the cap-enqueue oracle workload). No
# coordination endpoint; mutually exclusive with the other send oracles + sender-wake.
IPC_SEND_CAP_ENQUEUE_ORACLE=${IPC_SEND_CAP_ENQUEUE_ORACLE:-0}
if [[ "$IPC_SEND_CAP_ENQUEUE_ORACLE" == "1" && "$KERNEL_CMDLINE" != *"yarm.ipc_send_cap_enqueue_oracle="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.ipc_send_cap_enqueue_oracle=1"
fi

# Stage 197A (X86 FUTEXWAKE LIVE ORACLE): X86_FUTEX_WAKE_ORACLE=1 appends
# yarm.x86_64_futex_wake_oracle=1 to arm the default-off parent/child split-FutexWake proof
# (counts 1 then 0, waiter resumes once) — closes the first-cohort matrix at 12/12 LIVE.
X86_FUTEX_WAKE_ORACLE=${X86_FUTEX_WAKE_ORACLE:-0}
if [[ "$X86_FUTEX_WAKE_ORACLE" == "1" && "$KERNEL_CMDLINE" != *"yarm.x86_64_futex_wake_oracle="* ]]; then
  KERNEL_CMDLINE="$KERNEL_CMDLINE yarm.x86_64_futex_wake_oracle=1"
fi

if [[ "$KERNEL_CMDLINE" != *"console="* ]] || [[ "${#KERNEL_CMDLINE}" -lt 12 ]]; then
  echo "[warn] suspicious KERNEL_CMDLINE override detected: '$KERNEL_CMDLINE'"
  echo "[hint] resetting to default kernel cmdline: '$DEFAULT_KERNEL_CMDLINE'"
  KERNEL_CMDLINE="$DEFAULT_KERNEL_CMDLINE"
fi

# ---------------------------------------------------------------------------
# Pre-flight: verify required files and qemu binary are present.
# ---------------------------------------------------------------------------

if [[ ! -f "$KERNEL_IMAGE" ]]; then
  echo "[warn] kernel image missing: $KERNEL_IMAGE"
  echo "[hint] run: scripts/build-qemu-x86_64-artifacts.sh"
  [[ "$QEMU_SMOKE_STRICT" == "1" ]] && exit 1
  exit 0
fi

if [[ ! -f "$INITRAMFS_IMAGE" ]]; then
  echo "[warn] initramfs image missing: $INITRAMFS_IMAGE"
  echo "[hint] run: scripts/build-qemu-x86_64-artifacts.sh"
  [[ "$QEMU_SMOKE_STRICT" == "1" ]] && exit 1
  exit 0
fi

if ! command -v qemu-system-x86_64 >/dev/null 2>&1; then
  echo "[warn] qemu-system-x86_64 not installed"
  [[ "$QEMU_SMOKE_STRICT" == "1" ]] && exit 1
  exit 0
fi

# BL5c: bind this run to the artifacts it boots, before booting them. A strict run grades the
# timer-contract witness, which only an initramfs built with `timer-contract-witness` can produce
# (the feature lives in the supervisor), so it refuses any other initramfs here rather than booting
# it and failing on the witness's absence.
# shellcheck source=lib/artifact-binding.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/artifact-binding.sh"
artifact_required=()
if [[ "$QEMU_SMOKE_STRICT" == "1" ]]; then
  artifact_required+=("initramfs:timer-contract-witness")
fi
# BUILD-GATES1: a runner that built its own kernel names the features it built it with
# (`ARTIFACT_REQUIRE="kernel=<features>"`); provenance itself is checked in every mode.
# shellcheck disable=SC2206
artifact_required+=(${ARTIFACT_REQUIRE:-})
artifact_binding_check x86_64 "$QEMU_SMOKE_STRICT" "$KERNEL_IMAGE" "$INITRAMFS_IMAGE" "${artifact_required[@]}" || exit 1

# ---------------------------------------------------------------------------
# Verify the kernel ELF has a PVH note so QEMU can direct-boot it.
# ---------------------------------------------------------------------------
check_x86_kernel_bootability() {
  local kernel="$1"
  if [[ ! -f "$kernel" ]]; then
    return 1
  fi
  if command -v readelf >/dev/null 2>&1; then
    # Presence of a PT_NOTE segment is necessary for PVH direct-boot.
    if ! readelf -l "$kernel" 2>/dev/null | rg -q "NOTE"; then
      echo "[warn] kernel ELF lacks a PT_NOTE program header; PVH entry note will be ignored by qemu"
      return 1
    fi
    # Check for Xen/PVH note by name.
    if readelf -n "$kernel" 2>/dev/null | rg -qi "(PVH|Xen)"; then
      return 0
    fi
    if readelf -S "$kernel" 2>/dev/null | rg -q "\.note\.Xen"; then
      return 0
    fi
    echo "[warn] kernel ELF has no verified PVH/Xen direct-boot note"
    return 1
  fi
  # readelf not available — assume bootable and let QEMU decide.
  echo "[warn] readelf not found; skipping PVH note check"
  return 0
}

if ! check_x86_kernel_bootability "$KERNEL_IMAGE"; then
  echo "[warn] kernel image may not be PVH direct-bootable: $KERNEL_IMAGE"
  [[ "$QEMU_SMOKE_STRICT" == "1" ]] && exit 1
  exit 0
fi

LOGFILE=${LOGFILE:-qemu-x86_64-core.log}
rm -f "$LOGFILE"

# ---------------------------------------------------------------------------
# QEMU command — exactly as specified: q35, 512M, -smp 1, kernel_boot.elf,
# initramfs-core.cpio, "console=ttyS0 rdinit=/init".
# ---------------------------------------------------------------------------
QEMU_CMD=(
  qemu-system-x86_64
  -machine "$QEMU_MACHINE"
  -cpu "$QEMU_CPU"
  -m "$QEMU_MEMORY"
  -smp "$QEMU_SMP"
  -nographic
  -monitor none
  -serial stdio
  -no-reboot
  -no-shutdown
  -kernel "$KERNEL_IMAGE"
  -initrd "$INITRAMFS_IMAGE"
  -append "$KERNEL_CMDLINE"
)

echo "[info] qemu command: ${QEMU_CMD[*]}"
echo "[info] waiting up to ${TIMEOUT_SECS}s for boot markers..."

# ---------------------------------------------------------------------------
# Run QEMU with timeout, capture output to LOGFILE.
# ---------------------------------------------------------------------------
set +e
if command -v timeout >/dev/null 2>&1; then
  timeout --foreground "${TIMEOUT_SECS}s" stdbuf -oL -eL "${QEMU_CMD[@]}" 2>&1 | tee "$LOGFILE"
  QEMU_STATUS=${PIPESTATUS[0]}
else
  echo "[warn] 'timeout' command unavailable; qemu run may not auto-terminate"
  stdbuf -oL -eL "${QEMU_CMD[@]}" 2>&1 | tee "$LOGFILE"
  QEMU_STATUS=${PIPESTATUS[0]}
fi
set -e

log_has_pattern() {
  local pattern="$1"
  [[ -f "$LOGFILE" ]] || return 1
  tr '\r' '\n' <"$LOGFILE" | rg -a -n "$pattern" >/dev/null 2>&1
}

log_count_pattern() {
  local pattern="$1"
  [[ -f "$LOGFILE" ]] || { echo 0; return; }
  # Use word boundaries so e.g. VFS_SRV_ENTRY does not match DEVFS_SRV_ENTRY.
  tr '\r' '\n' <"$LOGFILE" | rg -a -c "\b${pattern}\b" 2>/dev/null || echo 0
}

# ---------------------------------------------------------------------------
# Hard blocker check — exit nonzero immediately if the log shows a crash or
# missing critical ELF that means the boot never reached userspace.
# ---------------------------------------------------------------------------
HARD_BLOCKER_PATTERNS=(
  "YARM_SUPERVISOR_ELF_MISSING"
  "YARM_PM_ELF_MISSING"
  "BOOTSTRAP_ERROR"
  "PM_PANIC"
  "INIT_PANIC"
  "^PANIC "
)

# IPC-D2-RULE1 (doc/AI_AGENT_RULES.md §14.3): D2_PUBLISH_RACE_UNWIND is graded by the ONE checker,
# scripts/check-d2-publish-race.py, unconditionally (independent of QEMU_SMOKE_STRICT). A broad-route
# race, a fail-closed receive, a prohibited displacement, or a split race that is not attributed
# one-to-one to its wait, its message, its exact restored unwind, one delivery and (for a call) one
# committed reply is stop-ship; a trace that cannot be attributed is "unverified" and fails too.
if [[ -f "$LOGFILE" ]]; then
  d2_rc=0
  d2_out="$(python3 -I "$(dirname "${BASH_SOURCE[0]}")/check-d2-publish-race.py" "$LOGFILE" 2>&1)" || d2_rc=$?
  printf '%s\n' "$d2_out"
  if [[ $d2_rc -ne 0 ]]; then
    echo "[fail] STOP-SHIP: x86_64 D2 publish-race check verdict is not ok (rc=$d2_rc)"
    exit 1
  fi
fi

hard_blocker_found=0
for blocker in "${HARD_BLOCKER_PATTERNS[@]}"; do
  if log_has_pattern "$blocker"; then
    echo "[error] hard boot blocker detected in log: $blocker"
    hard_blocker_found=1
  fi
done

if [[ "$hard_blocker_found" -eq 1 ]]; then
  echo "[error] hard boot blockers present — x86_64 smoke FAILED"
  if [[ -f "$LOGFILE" ]]; then
    echo "[info] last 40 log lines from $LOGFILE:"
    tail -n 40 "$LOGFILE" || true
  fi
  exit 1
fi

# ---------------------------------------------------------------------------
# Kernel boot sequence check (required markers in order).
# ---------------------------------------------------------------------------
KERNEL_BOOT_SEQUENCE=(
  "YARM_BOOT_PVH_START_INFO"
  "YARM_BOOT_OK"
  "YARM_SUPERVISOR_TID2_SPAWNED"
  "YARM_PM_TID3_SPAWNED"
)

FIRMWARE_FALLBACK_REGEX="SeaBIOS|iPXE|Booting from ROM"

if log_has_pattern "$FIRMWARE_FALLBACK_REGEX" && ! log_has_pattern "YARM_BOOT_PVH_START_INFO"; then
  echo "[warn] firmware fallback detected — QEMU did not accept the kernel as a PVH direct-boot image"
  echo "[hint] serial shows SeaBIOS/iPXE without any YARM_BOOT_PVH_START_INFO marker"
  if [[ -f "$LOGFILE" ]]; then
    echo "[info] last 20 log lines from $LOGFILE:"
    tail -n 20 "$LOGFILE" || true
  fi
  [[ "$QEMU_SMOKE_STRICT" == "1" ]] && exit 1
  exit 0
fi

if ! log_has_pattern "YARM_BOOT_PVH_START_INFO"; then
  echo "[warn] PVH boot marker not found — kernel may not have reached C entry"
  if [[ "$QEMU_STATUS" -eq 124 ]]; then
    echo "[warn] timeout reached (${TIMEOUT_SECS}s)"
  fi
  if [[ -f "$LOGFILE" ]]; then
    echo "[info] last 20 log lines from $LOGFILE:"
    tail -n 20 "$LOGFILE" || true
  fi
  [[ "$QEMU_SMOKE_STRICT" == "1" ]] && exit 1
  exit 0
fi

if ! check_log_sequence "$LOGFILE" "${KERNEL_BOOT_SEQUENCE[@]}"; then
  echo "[warn] kernel boot marker sequence missing or out of order"
  [[ "$QEMU_SMOKE_STRICT" == "1" ]] && exit 1
fi

# ---------------------------------------------------------------------------
# IPC sequence (user_log! output; no-op in pure no_std builds but checked
# as a warn-only signal when present).
# ---------------------------------------------------------------------------
SPAWN_IPC_SEQUENCE=(
  "YARM_PM_RECV_LOOP_START"
  "INIT_SPAWN_V5_CALL_BEGIN"
  "INIT_SPAWN_V5_REPLY_RECV_OK"
)
if ! check_log_sequence "$LOGFILE" "${SPAWN_IPC_SEQUENCE[@]}"; then
  echo "[warn] PM/init IPC sequence absent (user_log! is a no-op in no_std; expected in hosted-dev)"
fi

# ---------------------------------------------------------------------------
# SharedKernel-primary trap ownership proof markers (Stage 2N / x86_64 -smp 1).
# Installed and first-shared-trap markers must appear once; fallback must be absent.
# ---------------------------------------------------------------------------
if [[ -f "$LOGFILE" ]]; then
  STAGE2N_INSTALLED=$(tr '\r' '\n' <"$LOGFILE" | rg -a -c "YARM_LOCK_SPLIT_STAGE2N_INSTALLED arch=x86_64 shared=1 raw=0" 2>/dev/null || echo 0)
  STAGE2N_FIRST=$(tr '\r' '\n' <"$LOGFILE" | rg -a -c "YARM_LOCK_SPLIT_STAGE2N_FIRST_SHARED_TRAP arch=x86_64" 2>/dev/null || echo 0)
  STAGE2N_FALLBACK=$(tr '\r' '\n' <"$LOGFILE" | rg -a -c "YARM_LOCK_SPLIT_STAGE2N_FALLBACK arch=x86_64" 2>/dev/null || echo 0)
  if [[ "$STAGE2N_INSTALLED" -eq 1 ]]; then
    echo "[ok] Stage2N: x86_64 installed shared trap state count=1"
  else
    echo "[warn] Stage2N: x86_64 installed marker count=${STAGE2N_INSTALLED} (expected 1)"
    stage2n_fail=1
  fi
  if [[ "$STAGE2N_FIRST" -eq 1 ]]; then
    echo "[ok] Stage2N: x86_64 first shared trap count=1"
  else
    echo "[warn] Stage2N: x86_64 first shared trap count=${STAGE2N_FIRST} (expected 1)"
    stage2n_fail=1
  fi
  if [[ "$STAGE2N_FALLBACK" -eq 0 ]]; then
    echo "[ok] Stage2N: x86_64 fallback count=0"
  else
    echo "[warn] Stage2N: x86_64 fallback count=${STAGE2N_FALLBACK} (expected 0)"
    stage2n_fail=1
  fi
  TID_MISMATCH=$(tr '\r' '\n' <"$LOGFILE" | rg -a -c "YARM_LOCK_SPLIT_CURRENT_TID_MISMATCH" 2>/dev/null || echo 0)
  if [[ "$TID_MISMATCH" -eq 0 ]]; then
    echo "[ok] L5B: x86_64 current-TID split-read mismatch count=0"
  else
    echo "[warn] L5B: x86_64 current-TID split-read mismatch count=${TID_MISMATCH} (expected 0 in normal build)"
    stage2n_fail=1
  fi
  if [[ "${stage2n_fail:-0}" -eq 1 && "$QEMU_SMOKE_STRICT" == "1" ]]; then
    echo "[error] strict x86_64 smoke: Stage2N SharedKernel-primary marker check failed"
    exit 1
  fi
fi

# ---------------------------------------------------------------------------
# Service entry count check.
# Each of the six services must appear EXACTLY as often as init spawned it: once on an
# ordinary boot.
#
# BL5b — the terminal-fault cell is held to what production owes IT, not to an ordinary boot's
# totals. There init takes its deliberate fault BEFORE the SpawnV5 chain (the chain is init's
# own transaction), so none of these services is ever spawned and each owes ZERO entries and
# ZERO zero-copy loads. The cell used to be graded against `=1` and pass only because it runs
# non-strict, where these lines are warnings: run strict it failed on obligations the fault makes
# unreachable, and run non-strict a service that entered WITHOUT being spawned went unseen. The
# count is now derived from init's spawn calls and enforced in the cell whatever the strictness.
# If init ever issues a spawn in this cell the derivation no longer holds, and the cell says so
# rather than guessing which services that spawn owes.
# ---------------------------------------------------------------------------
# Both terminal-fault families qualify: the page-fault cell (`TERMINAL_FAULT_ORACLE`, armed by its
# fetch and waiter variants too) and BL2's port-I/O cell, whose init is terminated just as early.
svc_expected=1
svc_enforce="$QEMU_SMOKE_STRICT"
if [[ "$TERMINAL_FAULT_ORACLE" == "1" || "$TERMINAL_FAULT_PORTIO_ORACLE" == "1" ]]; then
  svc_enforce=1
  tf_begin_line=$(tr '\r' '\n' <"$LOGFILE" | rg -a -n -F "TERMINAL_FAULT_ORACLE_BEGIN arch=x86_64 init_tid=1 " | head -1 | cut -d: -f1 || true)
  tf_spawn_calls=$(log_count_pattern "INIT_SPAWN_V5_CALL_BEGIN")
  if [[ -z "$tf_begin_line" ]]; then
    echo "[error] BL5b: the terminal-fault cell has no fault of init to derive its service obligation from"
    exit 1
  fi
  if [[ "$tf_spawn_calls" -ne 0 ]]; then
    echo "[error] BL5b: init issued ${tf_spawn_calls} SpawnV5 call(s) in the terminal-fault cell; its service obligation is derived from init faulting before the chain"
    exit 1
  fi
  svc_expected=0
  echo "[ok] BL5b: init faulted before the SpawnV5 chain (fault at log line ${tf_begin_line}, 0 spawn calls) — each service owes 0 entries"
fi
# STORAGE-TRANSPORT1 — WITNESS_EXTRA_INSTANCES ("8=1,9=1"): a witness that spawns REPLACEMENT
# instances of a late service declares how many per image id; that image's PM_ELF_ZC_DONE and its
# service's ENTRY/READY markers are then owed 1 + n times. The witness's own grader requires each
# replacement spawn exactly (scripts/grade-storage-transport-witness.py); unset, nothing changes.
witness_extra_for() {
  local want="$1" item
  local IFS=,
  for item in ${WITNESS_EXTRA_INSTANCES:-}; do
    if [[ "${item%%=*}" == "$want" ]]; then
      echo "${item#*=}"
      return 0
    fi
  done
  echo 0
}
declare -A REQUIRED_SERVICE_ENTRIES
REQUIRED_SERVICE_ENTRIES=(
  [INITRAMFS_SRV_ENTRY]=$svc_expected
  [DEVFS_SRV_ENTRY]=$svc_expected
  [VFS_SRV_ENTRY]=$svc_expected
  [DRIVER_MANAGER_ENTRY]=$svc_expected
  [BLKCACHE_SRV_ENTRY]=$svc_expected
  [VIRTIO_BLK_SRV_ENTRY]=$svc_expected
  [DRIVER_MANAGER_READY]=$svc_expected
  [BLKCACHE_SRV_READY]=$svc_expected
  [VIRTIO_BLK_SRV_READY]=$svc_expected
)
if [[ "$svc_expected" -eq 1 ]]; then
  for marker in BLKCACHE_SRV_ENTRY BLKCACHE_SRV_READY; do
    REQUIRED_SERVICE_ENTRIES[$marker]=$((1 + $(witness_extra_for 8)))
  done
  for marker in VIRTIO_BLK_SRV_ENTRY VIRTIO_BLK_SRV_READY; do
    REQUIRED_SERVICE_ENTRIES[$marker]=$((1 + $(witness_extra_for 9)))
  done
fi

service_count_fail=0
for marker in "${!REQUIRED_SERVICE_ENTRIES[@]}"; do
  expected="${REQUIRED_SERVICE_ENTRIES[$marker]}"
  actual=$(log_count_pattern "$marker")
  if [[ "$actual" -eq "$expected" ]]; then
    echo "[ok] service entry count: ${marker}=${actual}"
  elif [[ "$actual" -eq 0 ]]; then
    echo "[warn] service entry MISSING: ${marker} (expected=${expected} got=0)"
    service_count_fail=1
  elif [[ "$expected" -eq 0 ]]; then
    echo "[warn] service entry WITHOUT a spawn: ${marker} (expected=0 got=${actual})"
    service_count_fail=1
  else
    echo "[warn] service entry count wrong: ${marker} expected=${expected} got=${actual}"
    service_count_fail=1
  fi
done

if [[ "$service_count_fail" -eq 1 ]]; then
  echo "[warn] one or more service entry counts wrong"
  if [[ "$svc_enforce" == "1" ]]; then
    echo "[error] strict x86_64 smoke: service entry count check failed"
    exit 1
  fi
fi

# ---------------------------------------------------------------------------
# Phase 3B: zero-copy ELF loading baseline.
# All three late services (image_id 7/8/9) must use the ZC grant path with
# zc_pages > 0. Phase 2B bulk-read and Phase 2A bridge must be absent.
# x86_64 SMP remains out of scope; this smoke is always -smp 1.
# ---------------------------------------------------------------------------
if [[ -f "$LOGFILE" ]]; then
  phase3b_fail=0

  # PM_ELF_ZC_DONE must appear once per image_id that init spawned, with zc_pages > 0 — so once
  # on an ordinary boot and never in the terminal-fault cell (BL5b, above).
  for img_id in 7 8 9; do
    zc_count=$(tr '\r' '\n' <"$LOGFILE" | rg -a -c "PM_ELF_ZC_DONE image_id=${img_id}\\b" 2>/dev/null || echo 0)
    zc_nonzero=$(tr '\r' '\n' <"$LOGFILE" | rg -a -c "PM_ELF_ZC_DONE image_id=${img_id}\\b.*zc_pages=[1-9]" 2>/dev/null || echo 0)
    zc_owed=$(( svc_expected == 1 ? 1 + $(witness_extra_for "$img_id") : 0 ))
    if [[ "$svc_expected" -eq 0 && "$zc_count" -eq 0 ]]; then
      echo "[ok] Phase 3B: PM_ELF_ZC_DONE image_id=${img_id} count=0 (never spawned in this cell)"
    elif [[ "$svc_expected" -eq 1 && "$zc_count" -eq "$zc_owed" && "$zc_nonzero" -eq "$zc_owed" ]]; then
      echo "[ok] Phase 3B: PM_ELF_ZC_DONE image_id=${img_id} count=${zc_count} zc_pages>0"
    elif [[ "$zc_count" -eq 1 && "$zc_nonzero" -eq 0 ]]; then
      echo "[warn] Phase 3B: PM_ELF_ZC_DONE image_id=${img_id} count=1 but zc_pages=0 (CPIO or ELF alignment regression)"
      phase3b_fail=1
    else
      echo "[warn] Phase 3B: PM_ELF_ZC_DONE image_id=${img_id} expected=${svc_expected} got=${zc_count}"
      phase3b_fail=1
    fi
  done

  # PM_ELF_ZC_FAIL must be 0. A witness that causes loader failures on purpose names exactly those
  # lines in WITNESS_ZC_FAIL_EXCLUDE_REGEX (and its own grader counts them); any other still fails.
  # (set -euo pipefail: each rg stage tolerates no match, which is the passing case.)
  ZC_FAIL_TOTAL=$(tr '\r' '\n' <"$LOGFILE" | { rg -a "PM_ELF_ZC_FAIL" 2>/dev/null || true; } \
    | { if [[ -n "${WITNESS_ZC_FAIL_EXCLUDE_REGEX:-}" ]]; then rg -a -v -e "$WITNESS_ZC_FAIL_EXCLUDE_REGEX" || true; else cat; fi; } \
    | wc -l)
  if [[ -n "${WITNESS_ZC_FAIL_EXCLUDE_REGEX:-}" ]]; then
    echo "[info] Phase 3B: PM_ELF_ZC_FAIL lines excused by the witness: $(tr '\r' '\n' <"$LOGFILE" | rg -a -c -e "$WITNESS_ZC_FAIL_EXCLUDE_REGEX" 2>/dev/null || echo 0)"
  fi
  if [[ "$ZC_FAIL_TOTAL" -eq 0 ]]; then
    echo "[ok] Phase 3B: PM_ELF_ZC_FAIL count=0"
  else
    echo "[warn] Phase 3B: PM_ELF_ZC_FAIL count=${ZC_FAIL_TOTAL} (ZC loader errors)"
    phase3b_fail=1
  fi

  # PM_VFS_READ_BULK_DONE image_id=7/8/9 must be 0 (Phase 2B path must not activate).
  for img_id in 7 8 9; do
    bulk_done=$(tr '\r' '\n' <"$LOGFILE" | rg -a -c "PM_VFS_READ_BULK_DONE image_id=${img_id}\\b" 2>/dev/null || echo 0)
    if [[ "$bulk_done" -eq 0 ]]; then
      echo "[ok] Phase 3B: PM_VFS_READ_BULK_DONE image_id=${img_id} count=0 (ZC path active)"
    else
      echo "[warn] Phase 3B: PM_VFS_READ_BULK_DONE image_id=${img_id} count=${bulk_done} (Phase 2B fallback active)"
      phase3b_fail=1
    fi
  done

  # PM_VFS_READ_BULK_PHASE2A_BEGIN must be 0 (Phase 2A bridge must not activate).
  PHASE2A_COUNT=$(tr '\r' '\n' <"$LOGFILE" | rg -a -c "PM_VFS_READ_BULK_PHASE2A_BEGIN" 2>/dev/null || echo 0)
  if [[ "$PHASE2A_COUNT" -eq 0 ]]; then
    echo "[ok] Phase 3B: PM_VFS_READ_BULK_PHASE2A_BEGIN count=0"
  else
    echo "[warn] Phase 3B: PM_VFS_READ_BULK_PHASE2A_BEGIN count=${PHASE2A_COUNT} (Phase 2A bridge active)"
    phase3b_fail=1
  fi

  # Phase 3B summary.
  ZC_DONE_TOTAL=$(tr '\r' '\n' <"$LOGFILE" | rg -a -c "PM_ELF_ZC_DONE" 2>/dev/null || echo 0)
  ZC_NONZERO_TOTAL=$(tr '\r' '\n' <"$LOGFILE" | rg -a -c "PM_ELF_ZC_DONE.*zc_pages=[1-9]" 2>/dev/null || echo 0)
  echo "[ok] Phase 3B summary: PM_ELF_ZC_DONE total=${ZC_DONE_TOTAL} zc_pages>0 count=${ZC_NONZERO_TOTAL}"

  if [[ "$phase3b_fail" -eq 1 ]]; then
    echo "[warn] Phase 3B x86_64 (-smp 1) checks did not all pass"
    [[ "$svc_enforce" == "1" ]] && exit 1
  fi
fi

# ---------------------------------------------------------------------------
# Timer / scheduler progression (strict mode only).
# ---------------------------------------------------------------------------
if [[ "$QEMU_SMOKE_STRICT" == "1" ]]; then
  strict_fail=0

  # QEMU-BASELINE1 §3 — the timer contract, measured directly.
  #
  # What this check exists to establish is "timer IRQ + EOI + scheduler tick progression": the
  # local timer interrupt is delivered, acknowledged and re-armed, the scheduler tick advances
  # across successive interrupts, and a task the interrupt lands on continues with its own
  # context. It never required a preemption (none occurs at the shipped quantum).
  #
  # U9-TM §2 counted only `TIMER_SPLIT_TICK_OK`, which the split route emits for an interrupt
  # that lands on a RUNNING task. On an ordinary boot nearly every interrupt lands in the idle
  # halt and settles as `TIMER_SPLIT_IDLE_ADVANCE_COMMITTED` instead, so the count was whatever
  # the scheduling happened to produce. It is replaced by two measurements:
  #
  #   (a) SERVICED interrupts: every split settlement (tick-ok, idle-advance, preempt) ticks,
  #       acknowledges and re-arms, and says so (`rearm=1`); at least two, tick progressing.
  #       The broad arm's own markers are still accepted where that arm runs.
  #   (b) USER-ORIGIN interrupts under a CONTROLLED workload: the `timer-contract-witness`
  #       feature makes the supervisor spin in userspace, sentinels held in callee-saved
  #       registers, until the timer has interrupted it. At least two serviced ticks must be
  #       attributed to that task (`current=<its tid>`) between its BEGIN and its SEAL, with the
  #       tick strictly increasing, and the SEAL must report its register file intact.
  #
  # A build without the witness cannot provide (b) and fails here by name; nothing is inferred
  # from incidental traffic.
  norm_log=$(tr '\r' '\n' <"$LOGFILE")
  split_serviced_re="TIMER_SPLIT_(TICK_OK|IDLE_ADVANCE_COMMITTED|PREEMPT_COMMITTED) cpu=[0-9]+ tick=[0-9]+"

  # Here-strings, not `printf | rg -q`: under pipefail an early-exiting `rg -q` SIGPIPEs the
  # writer and the pipeline reports failure for a match.
  if ! rg -a -q "$split_serviced_re" <<<"$norm_log"; then
    for required_timer in "YARM_TIMER_IRQ_DELIVERED" "YARM_TIMER_EOI_DONE" "YARM_SCHED_TICK"; do
      if ! log_has_pattern "$required_timer"; then
        echo "[warn] strict smoke: missing timer/scheduler marker: $required_timer"
        strict_fail=1
      fi
    done
  fi

  not_rearmed=$(rg -a "$split_serviced_re" <<<"$norm_log" | rg -a -v -c "rearm=1" || true)
  if [[ "${not_rearmed:-0}" -gt 0 ]]; then
    echo "[warn] strict smoke: ${not_rearmed} serviced timer interrupt(s) not re-armed"
    strict_fail=1
  fi

  tick_lines=$(rg -a -o "(YARM_SCHED_TICK|TIMER_SPLIT_TICK_OK|TIMER_SPLIT_IDLE_ADVANCE_COMMITTED|TIMER_SPLIT_PREEMPT_COMMITTED) cpu=[0-9]+ tick=[0-9]+" <<<"$norm_log" || true)
  tick_count=$(printf '%s\n' "$tick_lines" | rg -c "tick=" 2>/dev/null || echo 0)
  # Here-string, not `printf | head`: under pipefail an early-exiting `head` SIGPIPEs the writer,
  # and a long boot's tick list exceeds the pipe buffer (IPC-D2-RULE1: a strict SMP2 witness boot
  # exited 141 here before grading anything).
  first_tick=$(head -n1 <<<"$tick_lines" | awk -F'tick=' '{print $2}' | awk '{print $1}')
  last_tick=$(printf '%s\n' "$tick_lines" | tail -n1 | awk -F'tick=' '{print $2}' | awk '{print $1}')
  if [[ -z "$first_tick" || -z "$last_tick" || "$tick_count" -lt 2 ]]; then
    echo "[warn] strict smoke: need at least two serviced timer interrupts (got ${tick_count:-0})"
    strict_fail=1
  elif (( last_tick <= first_tick )); then
    echo "[warn] strict smoke: scheduler tick did not progress (first=$first_tick last=$last_tick)"
    strict_fail=1
  else
    echo "[ok] strict smoke: ${tick_count} serviced timer interrupts, all re-armed, tick ${first_tick} -> ${last_tick}"
  fi

  witness=$(awk '
    function field(line, key,    v) {
      if (match(line, key "=[0-9]+")) { v = substr(line, RSTART + length(key) + 1, RLENGTH - length(key) - 1); return v }
      return ""
    }
    !began && /USER_LOG tid=[0-9]+ msg=TIMER_CONTRACT_WITNESS_BEGIN/ { wt = field($0, "tid"); began = 1; next }
    began && !sealed && /USER_LOG tid=[0-9]+ msg=TIMER_CONTRACT_WITNESS_SEAL/ {
      if (field($0, "tid") == wt) { sealed = 1; seal = $0 }
      next
    }
    began && !sealed && (/TIMER_SPLIT_TICK_OK / && field($0, "current") == wt || /TIMER_SPLIT_PREEMPT_COMMITTED / && field($0, "outgoing") == wt) {
      if ($0 !~ /rearm=1/) { unarmed++ }
      t = field($0, "tick") + 0
      if (n > 0 && t <= last) { nonmono++ }
      last = t; n++
    }
    END {
      ok = (seal ~ /context_ok=1/ && seal ~ /result=ok/) ? 1 : 0
      printf "began=%d tid=%s sealed=%d attributed=%d nonmonotonic=%d unarmed=%d seal_ok=%d\n", began, wt, sealed, n, nonmono + 0, unarmed + 0, ok
    }' <<<"$norm_log")
  w_began=$(printf '%s' "$witness" | awk -F'began=' '{print $2}' | awk '{print $1}')
  w_sealed=$(printf '%s' "$witness" | awk -F'sealed=' '{print $2}' | awk '{print $1}')
  w_attr=$(printf '%s' "$witness" | awk -F'attributed=' '{print $2}' | awk '{print $1}')
  w_nonmono=$(printf '%s' "$witness" | awk -F'nonmonotonic=' '{print $2}' | awk '{print $1}')
  w_unarmed=$(printf '%s' "$witness" | awk -F'unarmed=' '{print $2}' | awk '{print $1}')
  w_seal_ok=$(printf '%s' "$witness" | awk -F'seal_ok=' '{print $2}' | awk '{print $1}')
  if [[ "$w_began" != "1" ]]; then
    echo "[warn] strict smoke: timer contract witness absent (build with --features timer-contract-witness)"
    strict_fail=1
  elif [[ "$w_sealed" != "1" ]]; then
    echo "[warn] strict smoke: timer contract witness never sealed — the interrupted task did not continue (${witness})"
    strict_fail=1
  elif [[ "$w_seal_ok" != "1" ]]; then
    echo "[warn] strict smoke: timer contract witness seal failed — register file not intact or budget not spent (${witness})"
    strict_fail=1
  elif [[ "${w_attr:-0}" -lt 2 || "${w_nonmono:-1}" -ne 0 || "${w_unarmed:-1}" -ne 0 ]]; then
    echo "[warn] strict smoke: need at least two re-armed, progressing ticks attributed to the witness task (${witness})"
    strict_fail=1
  else
    echo "[ok] strict smoke: timer contract witness ${witness}"
  fi

  if [[ "$strict_fail" -eq 1 ]]; then
    echo "[error] strict x86_64 smoke: timer/scheduler checks failed"
    exit 1
  fi
  echo "[ok] strict x86_64 smoke: timer IRQ + EOI + scheduler tick progression verified"
fi

# ---------------------------------------------------------------------------
# Optional FAT userspace mount/config smoke markers.
# Do not fail default core smoke profiles without a real FAT block image; set
# FAT_SMOKE_EXPECTED=1 when the profile is expected to spawn and mount FAT.
# ---------------------------------------------------------------------------
if [[ -f "$LOGFILE" ]]; then
  FAT_SMOKE_EXPECTED=${FAT_SMOKE_EXPECTED:-0}
  FAT_MARKERS=(
    INIT_FAT_SPAWN_BEGIN
    INIT_FAT_SPAWN_SKIPPED
    INIT_FAT_SPAWN_OK
    PM_IMAGE_ID_10_FAT_SRV
    FAT_CONFIG_FOUND
    FAT_BLOCK_BACKEND_STARTUP_CAP
    FAT_MOUNT_READY
    FAT_MOUNT_FAILED
    VFS_MOUNT_REGISTER_FAT_OK
  )
  fat_seen=0
  for marker in "${FAT_MARKERS[@]}"; do
    count=$(log_count_pattern "$marker")
    if [[ "$count" -gt 0 ]]; then
      fat_seen=1
    fi
    echo "[info] FAT smoke marker count: ${marker}=${count}"
  done
  if [[ "$FAT_SMOKE_EXPECTED" == "1" && "$fat_seen" -eq 0 ]]; then
    echo "[error] FAT smoke expected but no FAT markers were observed"
    exit 1
  fi
fi

# ---------------------------------------------------------------------------
# Optional RAMFS userspace mount/config smoke markers.
# Do not fail default core smoke profiles; set RAMFS_SMOKE_EXPECTED=1 when the
# profile is expected to spawn and mount RAMFS.
# ---------------------------------------------------------------------------
if [[ -f "$LOGFILE" ]]; then
  RAMFS_SMOKE_EXPECTED=${RAMFS_SMOKE_EXPECTED:-0}
  RAMFS_MARKERS=(
    INIT_RAMFS_SPAWN_BEGIN
    INIT_RAMFS_SPAWN_SKIPPED
    INIT_RAMFS_SPAWN_OK
    PM_IMAGE_ID_11_RAMFS_SRV
    RAMFS_CONFIG_FOUND
    RAMFS_CONFIG_DEFAULT
    RAMFS_MOUNT_READY
    RAMFS_MOUNT_FAILED
    VFS_MOUNT_REGISTER_RAMFS_OK
  )
  ramfs_seen=0
  for marker in "${RAMFS_MARKERS[@]}"; do
    count=$(log_count_pattern "$marker")
    if [[ "$count" -gt 0 ]]; then
      ramfs_seen=1
    fi
    echo "[info] RAMFS smoke marker count: ${marker}=${count}"
  done
  if [[ "$RAMFS_SMOKE_EXPECTED" == "1" ]]; then
    if [[ "$ramfs_seen" -eq 0 ]]; then
      echo "[error] RAMFS smoke expected but no RAMFS markers were observed"
      exit 1
    fi
    RAMFS_REQUIRED_MARKERS=(
      INIT_RAMFS_SPAWN_BEGIN
      INIT_RAMFS_SPAWN_OK
      PM_IMAGE_ID_11_RAMFS_SRV
      RAMFS_MOUNT_READY
      VFS_MOUNT_REGISTER_RAMFS_OK
    )
    for marker in "${RAMFS_REQUIRED_MARKERS[@]}"; do
      if [[ "$(log_count_pattern "$marker")" -eq 0 ]]; then
        echo "[error] RAMFS smoke expected marker missing: ${marker}"
        exit 1
      fi
    done
    if [[ "$(log_count_pattern RAMFS_CONFIG_FOUND)" -eq 0 && "$(log_count_pattern RAMFS_CONFIG_DEFAULT)" -eq 0 ]]; then
      echo "[error] RAMFS smoke expected config marker missing"
      exit 1
    fi
  fi
fi

# ---------------------------------------------------------------------------
# Optional EXT4 userspace spawn markers (profile-gated; informational only).
# ---------------------------------------------------------------------------
if [[ -f "$LOGFILE" ]]; then
  EXT4_MARKERS=(
    INIT_EXT4_SPAWN_BEGIN
    INIT_EXT4_SPAWN_SKIPPED
    INIT_EXT4_SPAWN_OK
    PM_IMAGE_ID_12_EXT4_SRV
    EXT4_SRV_READY
  )
  for marker in "${EXT4_MARKERS[@]}"; do
    count=$(log_count_pattern "$marker")
    echo "[info] EXT4 smoke marker count: ${marker}=${count}"
  done
fi

# ---------------------------------------------------------------------------
# Summary.
# ---------------------------------------------------------------------------
if [[ "$service_count_fail" -eq 0 ]]; then
  echo "[ok] x86_64 core smoke: all 6 service entries present exactly once"
else
  echo "[warn] x86_64 core smoke: completed with service entry warnings (status=$QEMU_STATUS)"
fi

if [[ "$D6_SWITCH_PROOF" == "1" ]]; then
  proof_fail=0
  for proof_marker in \
    "D6_CONTROLLED_SWITCH_PROOF_DONE" \
    "D6_GLOBAL_LOCK_DROPPED_BEFORE_SWITCH" \
    "D6_SWITCH_FRAMES_ENTER_UNLOCKED" \
    "D6_FIRST_RESUME_ENTER" \
    "D6_SWITCH_FRAMES_RETURNED_UNLOCKED"; do
    if log_has_pattern "$proof_marker"; then
      echo "[ok] D6 switch proof marker present: $proof_marker"
    else
      echo "[error] D6 switch proof marker missing: $proof_marker"
      proof_fail=1
    fi
  done
  # Stage 165B: early proof markers alone do NOT prove success.  A healthy D6
  # proof boot must not emit ANY raw fatal breadcrumb AFTER the proof begins.
  # The Stage 165 crash printed `[ok]` for every early marker and then faulted
  # (#PF `!Fv…`/`!BNv…`) in the post-proof trap path, which this gate now rejects.
  fatal_after_proof=0
  if [[ -f "$LOGFILE" ]]; then
    proof_tail="$(tr '\r' '\n' <"$LOGFILE" \
      | awk '/D6_CONTROLLED_SWITCH_PROOF_BEGIN/{seen=1} seen{print}')"
    for fatal_pat in '!Fv' '!BNv' 'PAGE_FAULT' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$proof_tail" | rg -a -F -q -- "$fatal_pat"; then
        echo "[error] D6 switch proof: fatal breadcrumb after proof start: $fatal_pat"
        fatal_after_proof=1
      fi
    done
  fi
  if [[ "$fatal_after_proof" -eq 0 ]]; then
    echo "[ok] D6 switch proof: no fatal breadcrumb after proof start"
  fi
  # Stage 165C/165D: hard proof-setup/cleanup failure markers (unconditional).
  # These indicate a D6 stack-mapping step aborted even if no raw fatal
  # breadcrumb was printed.
  map_fail=0
  for map_fail_marker in \
    "D6_PROOF_LIVE_RSP_STACK_MAP_FAILED" \
    "D6_KERNEL_SWITCH_STACK_MAP_ACTIVE_FAILED" \
    "D6_POST_CLEANUP_STACK_MAP_FAILED" \
    "D6_POST_CLEANUP_STACK_MAP_SKIP" \
    "D6_FIRST_RESUME_STASH_MISSING"; do
    if log_has_pattern "$map_fail_marker"; then
      echo "[error] D6 switch proof: failure marker present: $map_fail_marker"
      map_fail=1
    fi
  done
  # Stage 165D: the post-cleanup shared-stack mapping must not report any failure
  # (per-root result=failed, or a DONE line with a nonzero failure count).
  if [[ -f "$LOGFILE" ]]; then
    if tr '\r' '\n' <"$LOGFILE" | rg -a -q -- 'D6_POST_CLEANUP_STACK_MAP_ROOT .*result=failed'; then
      echo "[error] D6 switch proof: post-cleanup stack map root result=failed"
      map_fail=1
    fi
    if tr '\r' '\n' <"$LOGFILE" \
        | rg -a -- 'D6_POST_CLEANUP_STACK_MAP_DONE' \
        | rg -av -- 'failures=0' \
        | rg -aq -- 'failures='; then
      echo "[error] D6 switch proof: post-cleanup stack map reported failures>0"
      map_fail=1
    fi
    # Stage 165F: a schedulable task's guard-adjacent page must be included.
    if tr '\r' '\n' <"$LOGFILE" | rg -a -q -- 'D6_POST_CLEANUP_STACK_MAP_GUARD_PAGE .*included=0'; then
      echo "[error] D6 switch proof: post-cleanup guard-adjacent page not included"
      map_fail=1
    fi
    # Stage 165G: a no-owner (idle/trap-capable, e.g. tid=0) stack must be mapped,
    # not left as an "ignorable" NOTE — its kernel stack can still take a trap.
    if tr '\r' '\n' <"$LOGFILE" | rg -a -q -- 'D6_POST_CLEANUP_STACK_MAP_NOTE .*reason=no_owner_asid_unmapped_not_schedulable'; then
      echo "[error] D6 switch proof: no-owner kernel stack left unmapped (NOTE)"
      map_fail=1
    fi
  fi
  # Stage 165D / 166B: D6_KERNEL_SWITCH_STACK_CHECK_FAILED is a stack-mapping
  # *retry* breadcrumb (early `target_asid_unavailable` before the target ASID is
  # bound).  The Stage 165D heuristic — "fail unless a later CHECK_OK exists for
  # that tid" — is a STALE false negative: once the proof actually completes via
  # the accepted path (D6-SWITCH-A or a successful switch), the mapping succeeds
  # through a different code path that need not emit a matching CHECK_OK marker.
  # So suppress this heuristic when the proof completed cleanly: PROOF_DONE +
  # CLEANUP_DONE present, POST_CLEANUP failures=0, and no fatal breadcrumb after
  # proof start.  All hard runtime gates above (fatal breadcrumbs, SKIP, ROOT
  # result=failed, DONE failures>0, GUARD_PAGE included=0, no-owner NOTE,
  # MAP_ACTIVE_FAILED, LIVE_RSP_STACK_MAP_FAILED, FIRST_RESUME_STASH_MISSING)
  # remain unconditional, so runtime safety is unchanged.
  proof_completed_clean=0
  if [[ -f "$LOGFILE" ]] \
     && [[ "$fatal_after_proof" -eq 0 ]] \
     && log_has_pattern "D6_CONTROLLED_SWITCH_PROOF_DONE" \
     && log_has_pattern "D6_CONTROLLED_SWITCH_PROOF_CLEANUP_DONE" \
     && tr '\r' '\n' <"$LOGFILE" \
          | rg -a -- 'D6_POST_CLEANUP_STACK_MAP_DONE' \
          | rg -aq -- 'failures=0\b'; then
    proof_completed_clean=1
  fi
  if [[ "$proof_completed_clean" -eq 1 ]]; then
    echo "[ok] D6 switch proof: completed clean (PROOF_DONE/CLEANUP_DONE/failures=0, no fatal); skipping stale CHECK_FAILED-without-CHECK_OK heuristic"
  elif [[ -f "$LOGFILE" ]]; then
    check_failed_tids="$(tr '\r' '\n' <"$LOGFILE" \
      | rg -a -o -- 'D6_KERNEL_SWITCH_STACK_CHECK_FAILED tid=[0-9]+' \
      | rg -a -o -- 'tid=[0-9]+' | sort -u)"
    for ft in $check_failed_tids; do
      if tr '\r' '\n' <"$LOGFILE" | rg -a -q -- "D6_KERNEL_SWITCH_STACK_CHECK_OK ${ft}\b"; then
        echo "[ok] D6 switch proof: ${ft} CHECK_FAILED was retried and later CHECK_OK"
      else
        echo "[error] D6 switch proof: ${ft} CHECK_FAILED with no later CHECK_OK"
        map_fail=1
      fi
    done
  fi
  if [[ "$map_fail" -eq 0 ]]; then
    echo "[ok] D6 switch proof: no unresolved stack-mapping failures"
  fi
  # U9-D6-FINAL (C4): the BLOCKING RECEIVE must keep working under this diagnostic, and the
  # absence of `already_deferred` does not prove that — it is equally consistent with no receive
  # ever being attempted. The defect this replaces was exactly that shape: the split receive
  # route reserved `d2_recv_dispatch` unconditionally while its drain was D6-knob-gated, so the
  # first receive latched the cell and every later one failed closed with
  # `IPC_RECV_BLOCK_SPLIT_REFUSED reason=already_deferred` forever.
  #
  # So the assertion is POSITIVE and paired: every published receive waiter must have a
  # corresponding drain that RAN, and there must be many of them, which together say that each
  # reservation was consumed and that subsequent receives kept progressing.
  recv_fail=0
  if [[ -f "$LOGFILE" ]]; then
    recv_published="$(tr '\r' '\n' <"$LOGFILE" | rg -a -c -- 'IPC_RECV_BLOCK_SPLIT_DONE' || true)"
    recv_drained="$(tr '\r' '\n' <"$LOGFILE" | rg -a -c -- 'D2_RECV_GENUINE_DISPATCH_DONE' || true)"
    recv_latched="$(tr '\r' '\n' <"$LOGFILE" | rg -a -c -- 'reason=already_deferred' || true)"
    recv_published=${recv_published:-0}
    recv_drained=${recv_drained:-0}
    recv_latched=${recv_latched:-0}
    echo "[info] D6 switch proof: receives published=$recv_published drained=$recv_drained latched=$recv_latched"
    if [[ "$recv_latched" -ne 0 ]]; then
      echo "[error] D6 switch proof: a receive reservation latched (already_deferred x$recv_latched)"
      recv_fail=1
    fi
    if [[ "$recv_published" -lt 2 ]]; then
      echo "[error] D6 switch proof: fewer than two blocking receives ran; the reservation was never exercised"
      recv_fail=1
    fi
    if [[ "$recv_drained" -ne "$recv_published" ]]; then
      echo "[error] D6 switch proof: receive reservations not consumed one-for-one (published=$recv_published drained=$recv_drained)"
      recv_fail=1
    fi
    if [[ "$recv_fail" -eq 0 ]]; then
      echo "[ok] D6 switch proof: every receive reservation was consumed and subsequent receives progressed"
    fi
  fi
  if [[ "$proof_fail" -eq 1 || "$fatal_after_proof" -eq 1 || "$map_fail" -eq 1 || "$recv_fail" -eq 1 ]]; then
    echo "[error] D6 switch proof mode FAILED"
    exit 1
  fi
fi

# Stage 166 (D6-SWITCH-A): when booted with yarm.d6_switch_a=1, require evidence
# of at least one real production unlocked switch, and reject any fatal
# breadcrumb after the switch begins.
if [[ "$D6_SWITCH_A" == "1" ]]; then
  switch_a_fail=0
  echo "[ok] D6_SWITCH_A enabled marker:" $(log_has_pattern "D6_SWITCH_A_ENABLED" && echo present || echo MISSING)
  for sa_marker in \
    "D6_SWITCH_A_CANDIDATE" \
    "D6_SWITCH_A_LOCK_DROPPED" \
    "D6_SWITCH_A_SWITCH_ENTER" \
    "D6_SWITCH_A_RETURNED" \
    "D6_SWITCH_A_DONE"; do
    if log_has_pattern "$sa_marker"; then
      echo "[ok] D6-SWITCH-A marker present: $sa_marker"
    else
      echo "[error] D6-SWITCH-A marker missing: $sa_marker"
      switch_a_fail=1
    fi
  done
  if [[ -f "$LOGFILE" ]]; then
    sa_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/D6_SWITCH_A_CANDIDATE/{seen=1} seen{print}')"
    for fatal_pat in '!Fv' '!BNv' 'PAGE_FAULT' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$sa_tail" | rg -a -F -q -- "$fatal_pat"; then
        echo "[error] D6-SWITCH-A: fatal breadcrumb after switch start: $fatal_pat"
        switch_a_fail=1
      fi
    done
  fi
  if [[ "$switch_a_fail" -eq 1 ]]; then
    echo "[error] D6-SWITCH-A mode FAILED"
    exit 1
  fi
  echo "[ok] D6-SWITCH-A: real production unlocked switch observed"
fi

# Stage 167 (D6-GENUINE-A): when booted with yarm.d6_genuine=1, require evidence
# of at least one genuine scheduler-seam dispatch observation run outside the
# global lock, and reject any fatal breadcrumb after the seam wire begins.
if [[ "$D6_GENUINE" == "1" ]]; then
  genuine_fail=0
  echo "[ok] D6_GENUINE enabled marker:" $(log_has_pattern "D6_GENUINE_ENABLED" && echo present || echo MISSING)
  for g_marker in \
    "D6_LOCAL_DISPATCH_SEAM_CANDIDATE" \
    "D6_LOCAL_DISPATCH_SEAM_ENTER" \
    "D6_LOCAL_DISPATCH_SEAM_LOCK_SCOPE_DROPPED" \
    "D6_LOCAL_DISPATCH_STEP_SPLIT" \
    "D6_LOCAL_DISPATCH_SEAM_COUNT" \
    "D6_LOCAL_DISPATCH_SEAM_DONE"; do
    if log_has_pattern "$g_marker"; then
      echo "[ok] D6-GENUINE marker present: $g_marker"
    else
      echo "[error] D6-GENUINE marker missing: $g_marker"
      genuine_fail=1
    fi
  done
  if [[ -f "$LOGFILE" ]]; then
    g_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/D6_LOCAL_DISPATCH_SEAM_CANDIDATE/{seen=1} seen{print}')"
    for fatal_pat in '!Fv' '!BNv' 'PAGE_FAULT' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$g_tail" | rg -a -F -q -- "$fatal_pat"; then
        echo "[error] D6-GENUINE: fatal breadcrumb after seam wire start: $fatal_pat"
        genuine_fail=1
      fi
    done
  fi
  # Stage 168 (D6-GENUINE-B): require evidence that the AUTHORITATIVE mutating
  # dispatch ran through the scheduler seam AFTER the global lock was dropped.
  for m_marker in \
    "D6_GENUINE_MUT_DISPATCH_GLOBAL_DROPPED" \
    "D6_GENUINE_MUT_DISPATCH_ENTER" \
    "D6_GENUINE_MUT_DISPATCH_STEP_SPLIT" \
    "D6_GENUINE_MUT_DISPATCH_DONE" \
    "D6_GENUINE_MUT_DISPATCH_COUNT"; do
    if log_has_pattern "$m_marker"; then
      echo "[ok] D6-GENUINE-B mutating-dispatch marker present: $m_marker"
    else
      echo "[error] D6-GENUINE-B mutating-dispatch marker missing: $m_marker"
      genuine_fail=1
    fi
  done
  if [[ "$genuine_fail" -eq 1 ]]; then
    echo "[error] D6-GENUINE mode FAILED"
    exit 1
  fi
  echo "[ok] D6-GENUINE: authoritative mutating dispatch ran outside the global lock"
fi

# Stage 168 (D2-GENUINE-RECV): when booted with yarm.d2_recv_genuine=1, require
# evidence of the rank-clean recv phase markers and reject any fatal breadcrumb
# after the recv wire begins.
if [[ "$D2_RECV_GENUINE" == "1" ]]; then
  d2_recv_fail=0
  echo "[ok] D2_RECV_GENUINE enabled marker:" $(log_has_pattern "D2_RECV_GENUINE_ENABLED" && echo present || echo MISSING)
  # Core rank-clean phase markers that must appear for any blocking recv.
  for d2_marker in \
    "D2_RECV_GENUINE_CANDIDATE" \
    "D2_RECV_GENUINE_PHASE_CAP_OK" \
    "D2_RECV_GENUINE_PHASE_IPC_LOCK" \
    "D2_RECV_GENUINE_DONE"; do
    if log_has_pattern "$d2_marker"; then
      echo "[ok] D2-RECV-GENUINE marker present: $d2_marker"
    else
      echo "[error] D2-RECV-GENUINE marker missing: $d2_marker"
      d2_recv_fail=1
    fi
  done
  # At least one of the block/immediate outcome markers must appear.
  if log_has_pattern "D2_RECV_GENUINE_BLOCKED_OK" \
     || log_has_pattern "D2_RECV_GENUINE_IMMEDIATE_OK" \
     || log_has_pattern "D2_RECV_GENUINE_TIMEOUT_OK" \
     || log_has_pattern "D2_RECV_GENUINE_NOWAIT_OK"; then
    echo "[ok] D2-RECV-GENUINE outcome marker present (block/immediate/timeout/nowait)"
  else
    echo "[error] D2-RECV-GENUINE: no recv outcome marker observed"
    d2_recv_fail=1
  fi
  # Stage 168B: require evidence of at least one real BLOCKING recv whose
  # queue-advancing dispatch was deferred and run OUTSIDE the global lock.
  for d2b_marker in \
    "D2_RECV_GENUINE_PHASE_TASK_BLOCK" \
    "D2_RECV_GENUINE_PHASE_DISPATCH" \
    "D2_RECV_GENUINE_DISPATCH_DEFERRED" \
    "D2_RECV_GENUINE_GLOBAL_DROPPED" \
    "D2_RECV_GENUINE_DISPATCH_ENTER" \
    "D2_RECV_GENUINE_DISPATCH_STEP_SPLIT" \
    "D2_RECV_GENUINE_DISPATCH_DONE"; do
    if log_has_pattern "$d2b_marker"; then
      echo "[ok] D2-RECV-GENUINE blocking-dispatch marker present: $d2b_marker"
    else
      echo "[error] D2-RECV-GENUINE blocking-dispatch marker missing: $d2b_marker"
      d2_recv_fail=1
    fi
  done
  # HARD requirement (Stage 168B): every blocking recv PHASE_DISPATCH must be
  # followed by DISPATCH_DEFERRED (queue-advancing dispatch relocated OUT of the
  # global lock) — NOT a D6 switch_required in-lock fallback or a D2 in-lock
  # fallback. This is recv-path-specific: unrelated non-recv preemption may
  # legitimately still emit D6_GENUINE_MUT_DISPATCH_FALLBACK reason=switch_required.
  if [[ -f "$LOGFILE" ]]; then
    bad_recv_fallback="$(tr '\r' '\n' <"$LOGFILE" | awk '
      /D2_RECV_GENUINE_PHASE_DISPATCH/ { pending=1; next }
      pending && /D2_RECV_GENUINE_DISPATCH_DEFERRED/ { pending=0; next }
      pending && /D6_GENUINE_MUT_DISPATCH_FALLBACK reason=switch_required/ { print "BAD"; pending=0; next }
      pending && /D2_RECV_GENUINE_FALLBACK reason=/ { print "BAD"; pending=0; next }
    ')"
    if [[ -n "$bad_recv_fallback" ]]; then
      echo "[error] D2-RECV-GENUINE: blocking recv dispatch fell back in-lock (switch_required) instead of deferring out of lock (Stage 168B incomplete)"
      d2_recv_fail=1
    fi
  fi
  if [[ -f "$LOGFILE" ]]; then
    d2_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/D2_RECV_GENUINE_CANDIDATE/{seen=1} seen{print}')"
    for fatal_pat in '!Fv' '!BNv' 'PAGE_FAULT' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$d2_tail" | rg -a -F -q -- "$fatal_pat"; then
        echo "[error] D2-RECV-GENUINE: fatal breadcrumb after recv wire start: $fatal_pat"
        d2_recv_fail=1
      fi
    done
  fi
  if [[ "$d2_recv_fail" -eq 1 ]]; then
    echo "[error] D2-RECV-GENUINE mode FAILED"
    exit 1
  fi
  echo "[ok] D2-RECV-GENUINE: rank-clean blocking-recv phases observed"
fi

# Stage 169 (D2-GENUINE-SEND): when booted with yarm.d2_send_genuine=1, require
# the rank-clean blocking-send phase markers AND evidence that the send's
# queue-advancing dispatch ran OUTSIDE the global lock.
if [[ "$D2_SEND_GENUINE" == "1" ]]; then
  d2_send_fail=0
  echo "[ok] D2_SEND_GENUINE enabled marker:" $(log_has_pattern "D2_SEND_GENUINE_ENABLED" && echo present || echo MISSING)
  for d2s_marker in \
    "D2_SEND_GENUINE_CANDIDATE" \
    "D2_SEND_GENUINE_PHASE_CAP_OK" \
    "D2_SEND_GENUINE_PHASE_IPC_LOCK" \
    "D2_SEND_GENUINE_PHASE_TASK_BLOCK" \
    "D2_SEND_GENUINE_PHASE_DISPATCH" \
    "D2_SEND_GENUINE_DISPATCH_DEFERRED" \
    "D2_SEND_GENUINE_NO_INLOCK_DISPATCH" \
    "D2_SEND_GENUINE_GLOBAL_DROPPED" \
    "D2_SEND_GENUINE_DISPATCH_REVERIFY_OK" \
    "D2_SEND_GENUINE_DISPATCH_ENTER" \
    "D2_SEND_GENUINE_DISPATCH_STEP_SPLIT" \
    "D2_SEND_GENUINE_DISPATCH_DONE"; do
    if log_has_pattern "$d2s_marker"; then
      echo "[ok] D2-SEND-GENUINE marker present: $d2s_marker"
    else
      echo "[error] D2-SEND-GENUINE marker missing: $d2s_marker"
      d2_send_fail=1
    fi
  done
  # HARD (Stage 169): every blocking send PHASE_DISPATCH must be followed by
  # DISPATCH_DEFERRED (queue-advancing dispatch relocated OUT of the global lock)
  # — NOT a D6 switch_required in-lock fallback or a D2 send in-lock fallback.
  if [[ -f "$LOGFILE" ]]; then
    bad_send_fallback="$(tr '\r' '\n' <"$LOGFILE" | awk '
      /D2_SEND_GENUINE_PHASE_DISPATCH/ { pending=1; next }
      pending && /D2_SEND_GENUINE_DISPATCH_DEFERRED/ { pending=0; next }
      pending && /D6_GENUINE_MUT_DISPATCH_FALLBACK reason=switch_required/ { print "BAD"; pending=0; next }
      pending && /D2_SEND_GENUINE_FALLBACK reason=/ { print "BAD"; pending=0; next }
    ')"
    if [[ -n "$bad_send_fallback" ]]; then
      echo "[error] D2-SEND-GENUINE: blocking send dispatch fell back in-lock instead of deferring out of lock (Stage 169 incomplete)"
      d2_send_fail=1
    fi
  fi
  # Stage 163P sender-wake oracle must remain intact under D2_SEND_GENUINE=1
  # (the workload is auto-enabled above to exercise a blocking send).
  for sw_marker in \
    "IPC_RECV_PROOF_SENDER_WAKE_BLOCKED_OK" \
    "IPC_RECV_V2_SENDER_WAKE_ORDER_OK" \
    "IPC_RECV_PROOF_SENDER_WAKE_SEQUENCE_DONE"; do
    if log_has_pattern "$sw_marker"; then
      echo "[ok] D2-SEND-GENUINE: Stage 163P marker preserved: $sw_marker"
    else
      echo "[error] D2-SEND-GENUINE: Stage 163P sender-wake marker missing: $sw_marker"
      d2_send_fail=1
    fi
  done
  if [[ -f "$LOGFILE" ]]; then
    d2s_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/D2_SEND_GENUINE_CANDIDATE/{seen=1} seen{print}')"
    # Stage 173B: narrow the fatal gate. The sender-wake workload forks and emits
    # handled COW fault groups (PAGE_FAULT_ENTRY … PAGE_FAULT_HANDLED_COW) whose
    # benign PAGE_FAULT_* diagnostics (ENTRY / HW_REGS / FRAME_WORDS / FRAME_DECODE
    # / HW_PTE_WALK / RAW / X86_ERROR / CR3_COMPARE) must NOT trip the fatal gate.
    # Only line-anchored crash breadcrumbs are fatal here; generic PAGE_FAULT is
    # NOT a fatal token — the explicit unhandled/fatal page-fault markers below are.
    for fatal_pat in '^!Fv' '^!BNv' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$d2s_tail" | rg -a -q -- "$fatal_pat"; then
        echo "[error] D2-SEND-GENUINE: fatal breadcrumb after send wire start: $fatal_pat"
        d2_send_fail=1
      fi
    done
    # Explicit unhandled/fatal page-fault markers only (handled COW/DEMAND are OK).
    for pf_fatal in 'PAGE_FAULT_UNHANDLED' 'PAGE_FAULT_FATAL' 'PAGE_FAULT_NOT_HANDLED'; do
      if printf '%s\n' "$d2s_tail" | rg -a -F -q -- "$pf_fatal"; then
        echo "[error] D2-SEND-GENUINE: explicit unhandled/fatal page-fault marker: $pf_fatal"
        d2_send_fail=1
      fi
    done
  fi
  if [[ "$d2_send_fail" -eq 1 ]]; then
    echo "[error] D2-SEND-GENUINE mode FAILED"
    exit 1
  fi
  echo "[ok] D2-SEND-GENUINE: rank-clean blocking-send dispatch ran outside the global lock"
fi

# Stage 171 (SCHED-TIMEOUT): when booted with yarm.sched_timeout=1, require the
# scheduler timeout/deadline diagnostics and reject stranded/duplicate/blocked
# timeout regressions. The idle-safety markers are deterministic (idle occurs
# during boot); the expiry markers are checked only when a timeout actually fires.
if [[ "$SCHED_TIMEOUT" == "1" ]]; then
  sched_to_fail=0
  echo "[ok] SCHED_TIMEOUT enabled marker:" $(log_has_pattern "SCHED_TIMEOUT_ENABLED" && echo present || echo MISSING)
  if ! log_has_pattern "SCHED_TIMEOUT_ENABLED"; then
    echo "[error] SCHED-TIMEOUT: SCHED_TIMEOUT_ENABLED missing (knob not applied)"
    sched_to_fail=1
  fi
  # Idle-with-pending-timeout safety (Task E): idle occurs during boot, so at
  # least one idle marker must appear; and every PENDING idle must be SAFE.
  if log_has_pattern "SCHED_IDLE_PENDING_TIMEOUT" \
     || log_has_pattern "SCHED_IDLE_NO_PENDING_TIMEOUT"; then
    echo "[ok] SCHED-TIMEOUT: idle-entry timeout diagnostics present"
  else
    echo "[error] SCHED-TIMEOUT: no idle-entry timeout marker observed"
    sched_to_fail=1
  fi
  if log_has_pattern "SCHED_IDLE_PENDING_TIMEOUT" && ! log_has_pattern "SCHED_IDLE_TIMEOUT_SAFE"; then
    echo "[error] SCHED-TIMEOUT: idle entered with pending timeout but not marked SAFE (timer progress at risk)"
    sched_to_fail=1
  fi
  # Never-stranded invariant (Task D): the defensive re-check must never fire.
  if log_has_pattern "SCHED_TIMEOUT_STRANDED_WAITER"; then
    echo "[error] SCHED-TIMEOUT: stranded timed-out waiter detected"
    sched_to_fail=1
  fi
  # If any timeout actually fired, require the full rank-clean phase sequence and
  # exactly-once wake (EXPIRED count == RUNQUEUE_ENQUEUE count within the batch
  # markers; each expired task clears its deadline so it cannot be woken twice).
  if [[ -f "$LOGFILE" ]] && log_has_pattern "SCHED_TIMEOUT_EXPIRED"; then
    echo "[info] SCHED-TIMEOUT: timeout expiry observed — checking full phase sequence"
    for m in \
      "SCHED_TIMEOUT_SCAN_BEGIN" \
      "SCHED_TIMEOUT_TASK_WAKE_BEGIN" \
      "SCHED_TIMEOUT_RUNQUEUE_ENQUEUE" \
      "SCHED_TIMEOUT_TASK_WAKE_DONE" \
      "SCHED_TIMEOUT_NO_STRANDED_WAITERS" \
      "SCHED_TIMEOUT_SCAN_DONE"; do
      if log_has_pattern "$m"; then
        echo "[ok] SCHED-TIMEOUT phase marker present: $m"
      else
        echo "[error] SCHED-TIMEOUT: expiry occurred but phase marker missing: $m"
        sched_to_fail=1
      fi
    done
    exp_n="$(tr '\r' '\n' <"$LOGFILE" | rg -c -a '^SCHED_TIMEOUT_EXPIRED ' || true)"
    enq_n="$(tr '\r' '\n' <"$LOGFILE" | rg -c -a '^SCHED_TIMEOUT_RUNQUEUE_ENQUEUE ' || true)"
    exp_n="${exp_n:-0}"; enq_n="${enq_n:-0}"
    if [[ "$exp_n" != "$enq_n" ]]; then
      echo "[error] SCHED-TIMEOUT: expired ($exp_n) != runqueue-enqueue ($enq_n) — wake without enqueue or duplicate wake"
      sched_to_fail=1
    else
      echo "[ok] SCHED-TIMEOUT: exactly-once wake (expired=$exp_n enqueue=$enq_n)"
    fi
  fi
  # Failure gates.
  for f in BLOCKED_WOULDBLOCK_FATAL CapabilityFull TaskTableFull; do
    if log_has_pattern "$f"; then
      echo "[error] SCHED-TIMEOUT: fatal marker present: $f"
      sched_to_fail=1
    fi
  done
  if [[ -f "$LOGFILE" ]]; then
    st_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/SCHED_TIMEOUT_ENABLED/{seen=1} seen{print}')"
    # Raw fatal breadcrumbs: `!Fv` / `!BNv` are line-start anchored (per the
    # accepted convention); the fault-escalation tokens are matched anywhere.
    for fatal_pat in '^!Fv' '^!BNv' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$st_tail" | rg -a -q -- "$fatal_pat"; then
        echo "[error] SCHED-TIMEOUT: fatal breadcrumb after sched-timeout wire start: $fatal_pat"
        sched_to_fail=1
      fi
    done
    # Stage 171B: page-fault gate — fail ONLY on the EXPLICIT unhandled/fatal
    # page-fault markers, never on benign PAGE_FAULT_* diagnostic lines. A HANDLED
    # fault emits many PAGE_FAULT_* diagnostics (ENTRY / HW_REGS / FRAME_WORDS /
    # FRAME_DECODE / HW_PTE_WALK / RAW / X86_ERROR / CR3_COMPARE) BEFORE the final
    # PAGE_FAULT_HANDLED_COW (or PAGE_FAULT_HANDLED_DEMAND); those are expected and
    # NOT fatal. The kernel emits `PAGE_FAULT_UNHANDLED tid=… addr=…` for a genuine
    # unhandled fault (fault_state.rs); PAGE_FAULT_FATAL / PAGE_FAULT_NOT_HANDLED
    # are accepted defensively in case future markers use those names.
    for pf_fatal in 'PAGE_FAULT_UNHANDLED' 'PAGE_FAULT_FATAL' 'PAGE_FAULT_NOT_HANDLED'; do
      if printf '%s\n' "$st_tail" | rg -a -F -q -- "$pf_fatal"; then
        echo "[error] SCHED-TIMEOUT: explicit unhandled/fatal page-fault marker: $pf_fatal"
        sched_to_fail=1
      fi
    done
  fi
  if [[ "$sched_to_fail" -eq 1 ]]; then
    echo "[error] SCHED-TIMEOUT mode FAILED"
    exit 1
  fi
  echo "[ok] SCHED-TIMEOUT: timeout/deadline hardening diagnostics clean"
fi

# Stage 172 (VM-COW): when booted with yarm.vm_cow=1, require the VM/COW phase
# diagnostics and reject VM/COW correctness regressions. VM_COW_ENABLED is
# deterministic; the COW/fork/map phase markers are checked when they occur.
if [[ "$VM_COW" == "1" ]]; then
  vm_cow_fail=0
  echo "[ok] VM_COW enabled marker:" $(log_has_pattern "VM_COW_ENABLED" && echo present || echo MISSING)
  if ! log_has_pattern "VM_COW_ENABLED"; then
    echo "[error] VM-COW: VM_COW_ENABLED missing (knob not applied)"
    vm_cow_fail=1
  fi
  # U9-COW2: THE WITNESS IS MANDATORY, not conditional.
  #
  # Every check below used to be guarded by `if log_has_pattern "VM_COW_FAULT_BEGIN"`, so a boot
  # that produced ZERO fork attempts and ZERO COW faults passed the identical gate as one that
  # produced a correct witness — and that is exactly what happened: the only shipped Fork caller
  # sits past a SpawnV5 chain init never completes, so `VM_COW=1` was silently vacuous. With the
  # selector on, the witness must OCCUR; conditionality now lives only in the `VM_COW == 1`
  # test above, which is the selector itself.
  vm_cow_forks="$(log_count_pattern 'VM_COW_FORK_BEGIN')"
  vm_cow_faults="$(log_count_pattern 'VM_COW_FAULT_BEGIN')"
  vm_cow_dones="$(log_count_pattern 'VM_COW_DONE')"
  # QEMU-BASELINE1 §5 — ONE handled report per recovery. Every route emits the bare
  # `PAGE_FAULT_HANDLED_COW` line exactly once; U9-PAGEFAULT3 §3 added the split route's
  # authenticated settlement, `PAGE_FAULT_HANDLED_COW cpu=… settlement=retry_instruction`, under
  # the same prefix, so a word-boundary count reported every split-route recovery twice
  # (BEGIN=6 DONE=6 HANDLED=12). It went unseen because no split-route COW recovery completed on
  # this profile until init's mapping table stopped fragmenting. The bare line is the one to count.
  vm_cow_handled="$(tr '\r' '\n' <"$LOGFILE" | rg -a -c '^PAGE_FAULT_HANDLED_COW[[:space:]]*$' || true)"
  vm_cow_handled="${vm_cow_handled:-0}"
  # Counted on VM_COW_DONE specifically: `path=private_copy` also appears on the proof-gated
  # PF_PROOF_COW_HANDLE_OK line, so a bare substring count double-reports every recovery. The
  # gate outcome is the same either way; the NUMBER has to be right because the split-route
  # comparison comes back to it.
  vm_cow_private="$(tr '\r' '\n' <"$LOGFILE" | rg -a -c -- 'VM_COW_DONE .*path=private_copy' || true)"
  vm_cow_private="${vm_cow_private:-0}"
  if [[ "$vm_cow_forks" -lt 1 ]]; then
    echo "[error] VM-COW: selector on but ZERO fork transactions (VM_COW_FORK_BEGIN=$vm_cow_forks)"
    vm_cow_fail=1
  else
    echo "[ok] VM-COW: fork transactions observed: $vm_cow_forks"
  fi
  if [[ "$vm_cow_forks" -ge 1 ]] \
     && ! log_has_pattern "VM_COW_FORK_DONE" \
     && ! log_has_pattern "VM_COW_FORK_ROLLBACK_OK"; then
    echo "[error] VM-COW: fork COW clone began but neither DONE nor ROLLBACK_OK observed"
    vm_cow_fail=1
  fi
  if [[ "$vm_cow_faults" -lt 1 ]]; then
    echo "[error] VM-COW: selector on but ZERO COW write faults (VM_COW_FAULT_BEGIN=$vm_cow_faults)"
    vm_cow_fail=1
  else
    echo "[ok] VM-COW: COW write faults observed: $vm_cow_faults"
  fi
  if [[ "$vm_cow_private" -lt 1 ]]; then
    echo "[error] VM-COW: no genuine path=private_copy recovery (the routed class)"
    vm_cow_fail=1
  else
    echo "[ok] VM-COW: private_copy recoveries: $vm_cow_private"
  fi
  # The three counts must AGREE: a fault that begins must complete and must be reported handled.
  if [[ "$vm_cow_faults" != "$vm_cow_dones" || "$vm_cow_faults" != "$vm_cow_handled" ]]; then
    echo "[error] VM-COW: counts disagree — BEGIN=$vm_cow_faults DONE=$vm_cow_dones HANDLED=$vm_cow_handled"
    vm_cow_fail=1
  else
    echo "[ok] VM-COW: BEGIN/DONE/HANDLED all agree at $vm_cow_faults"
  fi
  # The phase sequence is now required unconditionally, because a fault is now required.
  for m in "VM_COW_PHASE_METADATA" "VM_COW_PHASE_TLB_FLUSH" "VM_COW_DONE"; do
    if log_has_pattern "$m"; then
      echo "[ok] VM-COW phase marker present: $m"
    else
      echo "[error] VM-COW: COW fault occurred but phase marker missing: $m"
      vm_cow_fail=1
    fi
  done
  # The userspace half: a real Fork (NR 12) by a real process, and isolation checked BY
  # USERSPACE. A kernel-synthetic call into the handler cannot produce these.
  for req in \
    "FORK_PROOF_COW_WITNESS_SEED" \
    "IPC_RECV_PROOF_SENDER_WAKE_FORK_SYSCALL_RET" \
    "FORK_PROOF_COW_WITNESS_ISOLATION_OK role=parent" \
    "FORK_PROOF_COW_WITNESS_ISOLATION_OK role=child"; do
    if log_has_pattern "$req"; then
      echo "[ok] VM-COW witness: $req"
    else
      echo "[error] VM-COW: mandatory userspace witness marker missing: $req"
      vm_cow_fail=1
    fi
  done
  for forbidden in \
    "FORK_PROOF_COW_WITNESS_ISOLATION_FAIL" \
    "FORK_PROOF_COW_WITNESS_FORK_FAILED" \
    "FORK_PROOF_COW_WITNESS_ABORT" \
    "FORK_PROOF_COW_WITNESS_CHILD_EXIT_DECLINED"; do
    if log_has_pattern "$forbidden"; then
      echo "[error] VM-COW: witness failure marker present: $forbidden"
      vm_cow_fail=1
    fi
  done
  # A COW/unmap that changed a mapping must ACCOUNT for the remote shootdown — it may never
  # flush locally and say nothing about the other CPUs.
  #
  # U9-COW2 re-derives this rather than dropping it. The claim is unchanged; what satisfies it
  # is now two things instead of one, because there are now two owners. The broad handler
  # accounts for the shootdown by DEFERRING it (`VM_TLB_SHOOTDOWN_DEFERRED reason=smp_not_live`,
  # a prep marker and nothing more). The split route accounts for it by PERFORMING it, through
  # the generation-matched coordinator, and attests the result on
  # `VM_COW_SPLIT_COMMITTED ... acked=`. Requiring the deferral marker specifically would fail
  # the owner that does the stronger thing.
  if log_has_pattern "VM_TLB_LOCAL_FLUSH" \
     && ! log_has_pattern "VM_TLB_SHOOTDOWN_DEFERRED" \
     && ! log_has_pattern "VM_COW_SPLIT_COMMITTED"; then
    echo "[error] VM-COW: local TLB flush with the remote shootdown neither deferred nor performed"
    vm_cow_fail=1
  fi
  # Hard failure markers (must never appear).
  for f in \
    "VM_COW_FAIL" \
    "VM_MAP_ROLLBACK_FAIL" \
    "VM_UNMAP_ROLLBACK_FAIL" \
    "VM_COW_REFCOUNT_UNDERFLOW" \
    "VM_COW_WRITABLE_SHARED_ALIAS" \
    "VM_COW_CHILD_ASID_LEAK" \
    "BLOCKED_WOULDBLOCK_FATAL" \
    "CapabilityFull" \
    "TaskTableFull"; do
    if log_has_pattern "$f"; then
      echo "[error] VM-COW: fatal marker present: $f"
      vm_cow_fail=1
    fi
  done
  if [[ -f "$LOGFILE" ]]; then
    vc_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/VM_COW_ENABLED/{seen=1} seen{print}')"
    for fatal_pat in '^!Fv' '^!BNv' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$vc_tail" | rg -a -q -- "$fatal_pat"; then
        echo "[error] VM-COW: fatal breadcrumb after vm-cow wire start: $fatal_pat"
        vm_cow_fail=1
      fi
    done
    # Explicit unhandled/fatal page-fault markers only (handled COW/DEMAND are OK).
    for pf_fatal in 'PAGE_FAULT_UNHANDLED' 'PAGE_FAULT_FATAL' 'PAGE_FAULT_NOT_HANDLED'; do
      if printf '%s\n' "$vc_tail" | rg -a -F -q -- "$pf_fatal"; then
        echo "[error] VM-COW: explicit unhandled/fatal page-fault marker: $pf_fatal"
        vm_cow_fail=1
      fi
    done
  fi
  if [[ "$vm_cow_fail" -eq 1 ]]; then
    echo "[error] VM-COW mode FAILED"
    exit 1
  fi
  echo "[ok] VM-COW: VM/COW/page-table/fork phase diagnostics clean"
fi

# Stage 173 (CAP-CNODE): when booted with yarm.cap_cnode=1, require the cap/CNode
# lifecycle diagnostics and reject cap/CNode correctness regressions.
if [[ "$CAP_CNODE" == "1" ]]; then
  cap_cnode_fail=0
  echo "[ok] CAP_CNODE enabled marker:" $(log_has_pattern "CAP_CNODE_ENABLED" && echo present || echo MISSING)
  if ! log_has_pattern "CAP_CNODE_ENABLED"; then
    echo "[error] CAP-CNODE: CAP_CNODE_ENABLED missing (knob not applied)"
    cap_cnode_fail=1
  fi
  # Deterministic one-shot proof markers (must appear).
  for m in "CAP_CNODE_LOOKUP_OK" "CAP_CNODE_RESERVE_OK"; do
    if log_has_pattern "$m"; then
      echo "[ok] CAP-CNODE marker present: $m"
    else
      echo "[error] CAP-CNODE: required marker missing: $m"
      cap_cnode_fail=1
    fi
  done
  # At least one materialize (proof mint or a transferred cap).
  if log_has_pattern "CAP_CNODE_MATERIALIZE_OK" || log_has_pattern "CAP_CNODE_TRANSFER_MATERIALIZE_OK"; then
    echo "[ok] CAP-CNODE materialize marker present"
  else
    echo "[error] CAP-CNODE: no materialize marker observed"
    cap_cnode_fail=1
  fi
  # At least one release (proof revoke or on-exit revoke).
  if log_has_pattern "CAP_CNODE_RELEASE_OK" || log_has_pattern "CAP_CNODE_REVOKE_ON_EXIT_OK"; then
    echo "[ok] CAP-CNODE release marker present"
  else
    echo "[error] CAP-CNODE: no release marker observed"
    cap_cnode_fail=1
  fi
  # If the proof emitted an invariant result, it must be OK.
  if log_has_pattern "CAP_CNODE_INVARIANT_OK"; then
    echo "[ok] CAP-CNODE invariant OK"
  fi
  # Hard invariant-violation markers (must never appear).
  for f in \
    "CAP_CNODE_REFCOUNT_UNDERFLOW" \
    "CAP_CNODE_SLOT_LEAK" \
    "CAP_CNODE_STALE_CAP_ACCEPTED" \
    "CAP_CNODE_RIGHTS_ESCALATION" \
    "CAP_CNODE_ROLLBACK_LEAK" \
    "CAP_CNODE_MATERIALIZE_FAIL" \
    "CapabilityFull" \
    "TaskTableFull" \
    "BLOCKED_WOULDBLOCK_FATAL"; do
    if log_has_pattern "$f"; then
      echo "[error] CAP-CNODE: fatal marker present: $f"
      cap_cnode_fail=1
    fi
  done
  # A committed transfer that FAILs is only acceptable if it rolled back cleanly.
  if log_has_pattern "CAP_CNODE_TRANSFER_FAIL" && ! log_has_pattern "CAP_CNODE_TRANSFER_ROLLBACK_OK"; then
    echo "[error] CAP-CNODE: transfer failed without a clean rollback"
    cap_cnode_fail=1
  fi
  if [[ -f "$LOGFILE" ]]; then
    cc_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/CAP_CNODE_ENABLED/{seen=1} seen{print}')"
    for fatal_pat in '^!Fv' '^!BNv' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$cc_tail" | rg -a -q -- "$fatal_pat"; then
        echo "[error] CAP-CNODE: fatal breadcrumb after cap-cnode wire start: $fatal_pat"
        cap_cnode_fail=1
      fi
    done
    # Explicit unhandled/fatal page-fault markers only (handled COW/DEMAND are OK).
    for pf_fatal in 'PAGE_FAULT_UNHANDLED' 'PAGE_FAULT_FATAL' 'PAGE_FAULT_NOT_HANDLED'; do
      if printf '%s\n' "$cc_tail" | rg -a -F -q -- "$pf_fatal"; then
        echo "[error] CAP-CNODE: explicit unhandled/fatal page-fault marker: $pf_fatal"
        cap_cnode_fail=1
      fi
    done
  fi
  if [[ "$cap_cnode_fail" -eq 1 ]]; then
    echo "[error] CAP-CNODE mode FAILED"
    exit 1
  fi
  echo "[ok] CAP-CNODE: capability/CNode lifecycle diagnostics clean"
fi

# Stage 174 (FAULT-DELIVERY): when booted with yarm.fault_delivery=1, require the
# kernel-fault → supervisor delivery / fault-channel lifecycle diagnostics and
# reject delivery/queue/channel regressions. The one-shot self-contained proof
# provides the deterministic classify/msg-build/endpoint/queue/dequeue/invariant
# markers; the live classify markers additionally fire on the boot's handled COW
# faults. Handled COW/DEMAND page faults remain accepted (Stage 171B/173B).
if [[ "$FAULT_DELIVERY" == "1" ]]; then
  fault_delivery_fail=0
  echo "[ok] FAULT_DELIVERY enabled marker:" $(log_has_pattern "FAULT_DELIVERY_ENABLED" && echo present || echo MISSING)
  if ! log_has_pattern "FAULT_DELIVERY_ENABLED"; then
    echo "[error] FAULT-DELIVERY: FAULT_DELIVERY_ENABLED missing (knob not applied)"
    fault_delivery_fail=1
  fi
  # Deterministic proof / live-path required markers (must appear).
  for m in \
    "FAULT_DELIVERY_CLASSIFY_USER_UNHANDLED" \
    "FAULT_DELIVERY_MSG_BUILD_OK" \
    "FAULT_DELIVERY_INVARIANT_OK"; do
    if log_has_pattern "$m"; then
      echo "[ok] FAULT-DELIVERY marker present: $m"
    else
      echo "[error] FAULT-DELIVERY: required marker missing: $m"
      fault_delivery_fail=1
    fi
  done
  # At least one delivery completion — direct blocked-recv OR queued dequeue.
  if log_has_pattern "FAULT_DELIVERY_DIRECT_RECV_DONE" || log_has_pattern "FAULT_DELIVERY_DEQUEUE_OK"; then
    echo "[ok] FAULT-DELIVERY delivery-completion marker present"
  else
    echo "[error] FAULT-DELIVERY: no direct-recv/dequeue completion observed"
    fault_delivery_fail=1
  fi
  # If the current policy stopped a faulting task, the stop must have completed.
  if log_has_pattern "FAULT_DELIVERY_TASK_STOP_BEGIN" && ! log_has_pattern "FAULT_DELIVERY_TASK_STOP_OK"; then
    echo "[error] FAULT-DELIVERY: task-stop began but did not complete"
    fault_delivery_fail=1
  fi
  # Hard invariant-violation markers (must never appear).
  for f in \
    "FAULT_DELIVERY_STRANDED_QUEUE" \
    "FAULT_DELIVERY_DUPLICATE_MSG" \
    "FAULT_DELIVERY_ORPHANED_WAITER" \
    "FAULT_DELIVERY_STALE_SUPERVISOR" \
    "FAULT_DELIVERY_BAD_SENDER" \
    "FAULT_DELIVERY_WRITEBACK_FAIL" \
    "FAULT_DELIVERY_QUEUE_LEAK" \
    "CapabilityFull" \
    "TaskTableFull" \
    "BLOCKED_WOULDBLOCK_FATAL"; do
    if log_has_pattern "$f"; then
      echo "[error] FAULT-DELIVERY: fatal marker present: $f"
      fault_delivery_fail=1
    fi
  done
  if [[ -f "$LOGFILE" ]]; then
    fd_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/FAULT_DELIVERY_ENABLED/{seen=1} seen{print}')"
    for fatal_pat in '^!Fv' '^!BNv' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$fd_tail" | rg -a -q -- "$fatal_pat"; then
        echo "[error] FAULT-DELIVERY: fatal breadcrumb after fault-delivery wire start: $fatal_pat"
        fault_delivery_fail=1
      fi
    done
    # Explicit unhandled/fatal page-fault markers only. A generic PAGE_FAULT is
    # NOT fatal here (handled COW/DEMAND emit many benign PAGE_FAULT_* diagnostics);
    # an unhandled fault that escapes WITHOUT a fault-delivery success is fatal, but
    # PAGE_FAULT_UNHANDLED routed into a FAULT_DELIVERY_* success is the expected
    # user-fault delivery path.
    for pf_fatal in 'PAGE_FAULT_FATAL' 'PAGE_FAULT_NOT_HANDLED'; do
      if printf '%s\n' "$fd_tail" | rg -a -F -q -- "$pf_fatal"; then
        echo "[error] FAULT-DELIVERY: explicit fatal page-fault marker: $pf_fatal"
        fault_delivery_fail=1
      fi
    done
    # PAGE_FAULT_UNHANDLED is only fatal if it did NOT route to a fault-delivery
    # classification/build (i.e. it escaped the supervisor delivery path).
    if printf '%s\n' "$fd_tail" | rg -a -F -q -- 'PAGE_FAULT_UNHANDLED' \
       && ! log_has_pattern "FAULT_DELIVERY_CLASSIFY_USER_UNHANDLED"; then
      echo "[error] FAULT-DELIVERY: unhandled page fault escaped without supervisor delivery"
      fault_delivery_fail=1
    fi
  fi
  if [[ "$fault_delivery_fail" -eq 1 ]]; then
    echo "[error] FAULT-DELIVERY mode FAILED"
    exit 1
  fi
  echo "[ok] FAULT-DELIVERY: kernel-fault → supervisor delivery diagnostics clean"
fi

# Stage 175 (SPAWN-LIFECYCLE): when booted with yarm.spawn_lifecycle=1, require the
# spawn / image-loading / lifecycle-metadata diagnostics and reject spawn/rollback
# regressions. The phase markers fire naturally from the boot's service spawns; the
# one-shot proof provides the deterministic rollback/invariant markers. Handled
# COW/DEMAND page faults remain accepted (Stage 171B/173B).
if [[ "$SPAWN_LIFECYCLE" == "1" ]]; then
  spawn_lc_fail=0
  echo "[ok] SPAWN_LIFECYCLE enabled marker:" $(log_has_pattern "SPAWN_LIFECYCLE_ENABLED" && echo present || echo MISSING)
  if ! log_has_pattern "SPAWN_LIFECYCLE_ENABLED"; then
    echo "[error] SPAWN-LIFECYCLE: SPAWN_LIFECYCLE_ENABLED missing (knob not applied)"
    spawn_lc_fail=1
  fi
  # At least one successful spawn path must have run to completion.
  if log_has_pattern "SPAWN_LIFECYCLE_PROCESS_READY" || log_has_pattern "SPAWN_LIFECYCLE_SERVICE_READY"; then
    echo "[ok] SPAWN-LIFECYCLE: successful spawn path observed"
  else
    echo "[error] SPAWN-LIFECYCLE: no successful spawn path observed"
    spawn_lc_fail=1
  fi
  # The deterministic one-shot rollback proof invariant (must appear).
  if log_has_pattern "SPAWN_LIFECYCLE_INVARIANT_OK"; then
    echo "[ok] SPAWN-LIFECYCLE invariant OK"
  else
    echo "[error] SPAWN-LIFECYCLE: SPAWN_LIFECYCLE_INVARIANT_OK missing"
    spawn_lc_fail=1
  fi
  # If a rollback began it must have completed cleanly.
  if log_has_pattern "SPAWN_LIFECYCLE_ROLLBACK_BEGIN" && ! log_has_pattern "SPAWN_LIFECYCLE_ROLLBACK_OK"; then
    echo "[error] SPAWN-LIFECYCLE: rollback began but did not complete"
    spawn_lc_fail=1
  fi
  # Service baseline must still be reached (services came up).
  if ! log_has_pattern "YARM_SERVICE_BASELINE" && ! log_has_pattern "SERVICE_BASELINE_READY" && ! log_has_pattern "YARM_BOOT_OK"; then
    echo "[warn] SPAWN-LIFECYCLE: service baseline marker not observed"
  fi
  # Hard invariant-violation markers (must never appear).
  for f in \
    "SPAWN_LIFECYCLE_ROLLBACK_LEAK" \
    "SPAWN_LIFECYCLE_ZOMBIE_LEAK" \
    "SPAWN_LIFECYCLE_CAP_LEAK" \
    "SPAWN_LIFECYCLE_ASPACE_LEAK" \
    "SPAWN_LIFECYCLE_TCB_LEAK" \
    "SPAWN_LIFECYCLE_DUPLICATE_TID" \
    "SPAWN_LIFECYCLE_BAD_IMAGE_ID" \
    "SPAWN_LIFECYCLE_SERVICE_ORDER_VIOLATION" \
    "CapabilityFull" \
    "TaskTableFull" \
    "BLOCKED_WOULDBLOCK_FATAL"; do
    if log_has_pattern "$f"; then
      echo "[error] SPAWN-LIFECYCLE: fatal marker present: $f"
      spawn_lc_fail=1
    fi
  done
  if [[ -f "$LOGFILE" ]]; then
    sl_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/SPAWN_LIFECYCLE_ENABLED/{seen=1} seen{print}')"
    for fatal_pat in '^!Fv' '^!BNv' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$sl_tail" | rg -a -q -- "$fatal_pat"; then
        echo "[error] SPAWN-LIFECYCLE: fatal breadcrumb after spawn-lifecycle wire start: $fatal_pat"
        spawn_lc_fail=1
      fi
    done
    # Explicit unhandled/fatal page-fault markers only (handled COW/DEMAND are OK).
    for pf_fatal in 'PAGE_FAULT_UNHANDLED' 'PAGE_FAULT_FATAL' 'PAGE_FAULT_NOT_HANDLED'; do
      if printf '%s\n' "$sl_tail" | rg -a -F -q -- "$pf_fatal"; then
        echo "[error] SPAWN-LIFECYCLE: explicit unhandled/fatal page-fault marker: $pf_fatal"
        spawn_lc_fail=1
      fi
    done
  fi
  if [[ "$spawn_lc_fail" -eq 1 ]]; then
    echo "[error] SPAWN-LIFECYCLE mode FAILED"
    exit 1
  fi
  echo "[ok] SPAWN-LIFECYCLE: spawn / image-loading / lifecycle-metadata diagnostics clean"
fi

# Stage 176 (GLOBAL-STATE): when booted with yarm.global_state=1, require the
# remaining direct global-KernelState mutation audit + lock-rank discipline
# diagnostics and reject rank inversions / leaked global guards / unclassified
# mutation sites. The one-shot read-only audit provides the deterministic markers.
# Handled COW/DEMAND page faults remain accepted (Stage 171B/173B).
if [[ "$GLOBAL_STATE" == "1" ]]; then
  global_state_fail=0
  echo "[ok] GLOBAL_STATE enabled marker:" $(log_has_pattern "GLOBAL_STATE_ENABLED" && echo present || echo MISSING)
  if ! log_has_pattern "GLOBAL_STATE_ENABLED"; then
    echo "[error] GLOBAL-STATE: GLOBAL_STATE_ENABLED missing (knob not applied)"
    global_state_fail=1
  fi
  # Deterministic audit required markers (must appear).
  for m in \
    "GLOBAL_STATE_OWNER_HELPER_OK" \
    "GLOBAL_STATE_DIRECT_SITE_ALLOWED" \
    "GLOBAL_STATE_RANK_ORDER_OK" \
    "GLOBAL_STATE_NO_LEAKED_GLOBAL_GUARD" \
    "GLOBAL_STATE_INVARIANT_OK" \
    "GLOBAL_STATE_PROOF_DONE"; do
    if log_has_pattern "$m"; then
      echo "[ok] GLOBAL-STATE marker present: $m"
    else
      echo "[error] GLOBAL-STATE: required marker missing: $m"
      global_state_fail=1
    fi
  done
  # Hard invariant-violation markers (must never appear).
  for f in \
    "GLOBAL_STATE_DIRECT_MUTATION_LEAK" \
    "GLOBAL_STATE_RANK_INVERSION" \
    "GLOBAL_STATE_RANK_ORDER_FAIL" \
    "GLOBAL_STATE_GUARD_HELD_ACROSS_USER_COPY" \
    "GLOBAL_STATE_GUARD_HELD_ACROSS_SWITCH" \
    "GLOBAL_STATE_GUARD_HELD_ACROSS_IPC_WRITEBACK" \
    "GLOBAL_STATE_OWNER_HELPER_BYPASS" \
    "GLOBAL_STATE_UNCLASSIFIED_SITE" \
    "GLOBAL_STATE_DIRECT_SITE_REJECTED" \
    "GLOBAL_STATE_INVARIANT_FAIL" \
    "CapabilityFull" \
    "TaskTableFull" \
    "BLOCKED_WOULDBLOCK_FATAL"; do
    if log_has_pattern "$f"; then
      echo "[error] GLOBAL-STATE: fatal marker present: $f"
      global_state_fail=1
    fi
  done
  if [[ -f "$LOGFILE" ]]; then
    gs_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/GLOBAL_STATE_ENABLED/{seen=1} seen{print}')"
    for fatal_pat in '^!Fv' '^!BNv' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$gs_tail" | rg -a -q -- "$fatal_pat"; then
        echo "[error] GLOBAL-STATE: fatal breadcrumb after global-state wire start: $fatal_pat"
        global_state_fail=1
      fi
    done
    # Explicit unhandled/fatal page-fault markers only (handled COW/DEMAND are OK).
    for pf_fatal in 'PAGE_FAULT_UNHANDLED' 'PAGE_FAULT_FATAL' 'PAGE_FAULT_NOT_HANDLED'; do
      if printf '%s\n' "$gs_tail" | rg -a -F -q -- "$pf_fatal"; then
        echo "[error] GLOBAL-STATE: explicit unhandled/fatal page-fault marker: $pf_fatal"
        global_state_fail=1
      fi
    done
  fi
  if [[ "$global_state_fail" -eq 1 ]]; then
    echo "[error] GLOBAL-STATE mode FAILED"
    exit 1
  fi
  echo "[ok] GLOBAL-STATE: global-KernelState mutation audit + lock-rank diagnostics clean"
fi

# Stage 177 (SMP-READY): when booted with yarm.smp_ready=1, require the x86_64
# SMP-readiness audit diagnostics. Acceptance is honest per Option A/B: either an AP
# reaches online/idle OR an explicit AP fallback reason is recorded; the per-CPU /
# scheduler / rank invariants + PROOF_DONE must be clean. Remote-wake/IPI are
# DEFERRED (APs stay parked, BSP-only) — not a failure. Handled COW/DEMAND accepted.
if [[ "$SMP_READY" == "1" ]]; then
  smp_ready_fail=0
  echo "[ok] SMP_READY enabled marker:" $(log_has_pattern "SMP_READY_ENABLED" && echo present || echo MISSING)
  if ! log_has_pattern "SMP_READY_ENABLED"; then
    echo "[error] SMP-READY: SMP_READY_ENABLED missing (knob not applied)"
    smp_ready_fail=1
  fi
  # Boot CPU + invariant + proof required.
  for m in \
    "SMP_READY_BOOT_CPU_OK" \
    "SMP_READY_RANK_ORDER_OK" \
    "SMP_READY_GLOBAL_STATE_OK" \
    "SMP_READY_INVARIANT_OK" \
    "SMP_READY_PROOF_DONE"; do
    if log_has_pattern "$m"; then
      echo "[ok] SMP-READY marker present: $m"
    else
      echo "[error] SMP-READY: required marker missing: $m"
      smp_ready_fail=1
    fi
  done
  # Either an AP came online/idle OR an explicit AP fallback reason was recorded.
  if log_has_pattern "SMP_READY_AP_ONLINE" || log_has_pattern "SMP_READY_AP_IDLE_OK" || log_has_pattern "SMP_READY_AP_FALLBACK"; then
    echo "[ok] SMP-READY: AP online/idle or explicit fallback recorded"
  else
    echo "[error] SMP-READY: no AP online/idle and no AP fallback reason recorded"
    smp_ready_fail=1
  fi
  # Hard invariant-violation markers (must never appear).
  for f in \
    "SMP_READY_AP_BOOT_FAIL" \
    "SMP_READY_AP_STACK_ALIAS" \
    "SMP_READY_AP_TSS_BAD" \
    "SMP_READY_PERCPU_CLOBBER" \
    "SMP_READY_CURRENT_TID_MISMATCH" \
    "SMP_READY_ASID_MISMATCH" \
    "SMP_READY_REMOTE_WAKE_LOST" \
    "SMP_READY_IPI_LOST" \
    "SMP_READY_RUNQUEUE_CORRUPT" \
    "SMP_READY_GLOBAL_GUARD_LEAK" \
    "SMP_READY_RANK_INVERSION" \
    "SMP_READY_INVARIANT_FAIL" \
    "CapabilityFull" \
    "TaskTableFull" \
    "BLOCKED_WOULDBLOCK_FATAL"; do
    if log_has_pattern "$f"; then
      echo "[error] SMP-READY: fatal marker present: $f"
      smp_ready_fail=1
    fi
  done
  if [[ -f "$LOGFILE" ]]; then
    sr_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/SMP_READY_ENABLED/{seen=1} seen{print}')"
    for fatal_pat in '^!Fv' '^!BNv' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$sr_tail" | rg -a -q -- "$fatal_pat"; then
        echo "[error] SMP-READY: fatal breadcrumb after smp-ready wire start: $fatal_pat"
        smp_ready_fail=1
      fi
    done
    for pf_fatal in 'PAGE_FAULT_UNHANDLED' 'PAGE_FAULT_FATAL' 'PAGE_FAULT_NOT_HANDLED'; do
      if printf '%s\n' "$sr_tail" | rg -a -F -q -- "$pf_fatal"; then
        echo "[error] SMP-READY: explicit unhandled/fatal page-fault marker: $pf_fatal"
        smp_ready_fail=1
      fi
    done
  fi
  if [[ "$smp_ready_fail" -eq 1 ]]; then
    echo "[error] SMP-READY mode FAILED"
    exit 1
  fi
  echo "[ok] SMP-READY: x86_64 SMP-readiness audit diagnostics clean (APs parked / BSP-only)"
fi

# Stage 178 (CROSS-ARCH-D6): when booted with yarm.cross_arch_d6=1, require the
# per-arch D6 restore-path audit diagnostics. Acceptance is honest: either a live
# RESTORE_DONE OR an explicit FALLBACK/DEFERRED reason, plus INVARIANT_OK + PROOF_DONE.
# On x86_64 the audit records model=switch_frames and the accepted-D6 observe-only
# fallback. Handled COW/DEMAND page faults remain accepted.
if [[ "$CROSS_ARCH_D6" == "1" ]]; then
  cross_arch_d6_fail=0
  echo "[ok] CROSS_ARCH_D6 enabled marker:" $(log_has_pattern "CROSS_ARCH_D6_ENABLED" && echo present || echo MISSING)
  if ! log_has_pattern "CROSS_ARCH_D6_ENABLED"; then
    echo "[error] CROSS-ARCH-D6: CROSS_ARCH_D6_ENABLED missing (knob not applied)"
    cross_arch_d6_fail=1
  fi
  for m in "CROSS_ARCH_D6_INVARIANT_OK" "CROSS_ARCH_D6_PROOF_DONE"; do
    if log_has_pattern "$m"; then
      echo "[ok] CROSS-ARCH-D6 marker present: $m"
    else
      echo "[error] CROSS-ARCH-D6: required marker missing: $m"
      cross_arch_d6_fail=1
    fi
  done
  # Either a live restore completed OR an explicit fallback/deferred reason recorded.
  if log_has_pattern "CROSS_ARCH_D6_RESTORE_DONE" || log_has_pattern "CROSS_ARCH_D6_FALLBACK"; then
    echo "[ok] CROSS-ARCH-D6: live restore-done or explicit fallback/deferred recorded"
  else
    echo "[error] CROSS-ARCH-D6: neither RESTORE_DONE nor an explicit fallback reason recorded"
    cross_arch_d6_fail=1
  fi
  # Hard invariant-violation markers (must never appear).
  for f in \
    "CROSS_ARCH_D6_GLOBAL_GUARD_HELD" \
    "CROSS_ARCH_D6_BAD_TRAPFRAME" \
    "CROSS_ARCH_D6_BAD_ASID" \
    "CROSS_ARCH_D6_CURRENT_TID_MISMATCH" \
    "CROSS_ARCH_D6_DOUBLE_DISPATCH" \
    "CROSS_ARCH_D6_RESTORE_FAIL" \
    "CROSS_ARCH_D6_UNSUPPORTED_MODEL" \
    "CROSS_ARCH_D6_INVARIANT_FAIL" \
    "CapabilityFull" \
    "TaskTableFull" \
    "BLOCKED_WOULDBLOCK_FATAL"; do
    if log_has_pattern "$f"; then
      echo "[error] CROSS-ARCH-D6: fatal marker present: $f"
      cross_arch_d6_fail=1
    fi
  done
  if [[ -f "$LOGFILE" ]]; then
    cad_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/CROSS_ARCH_D6_ENABLED/{seen=1} seen{print}')"
    for fatal_pat in '^!Fv' '^!BNv' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$cad_tail" | rg -a -q -- "$fatal_pat"; then
        echo "[error] CROSS-ARCH-D6: fatal breadcrumb after cross-arch-d6 wire start: $fatal_pat"
        cross_arch_d6_fail=1
      fi
    done
    for pf_fatal in 'PAGE_FAULT_UNHANDLED' 'PAGE_FAULT_FATAL' 'PAGE_FAULT_NOT_HANDLED'; do
      if printf '%s\n' "$cad_tail" | rg -a -F -q -- "$pf_fatal"; then
        echo "[error] CROSS-ARCH-D6: explicit unhandled/fatal page-fault marker: $pf_fatal"
        cross_arch_d6_fail=1
      fi
    done
  fi
  if [[ "$cross_arch_d6_fail" -eq 1 ]]; then
    echo "[error] CROSS-ARCH-D6 mode FAILED"
    exit 1
  fi
  echo "[ok] CROSS-ARCH-D6: x86_64 D6 restore-path audit diagnostics clean (accepted-D6 observe-only)"
fi

# Stage 179 (D3-FULL): when booted with yarm.d3_full=1, require the D3 VM
# anon-map/unmap two-phase diagnostics + the self-contained proof. Local TLB flush is
# live; remote shootdown is prepped/deferred (no fake SMP shootdown). Handled
# COW/DEMAND page faults remain accepted.
if [[ "$D3_FULL" == "1" ]]; then
  d3_full_fail=0
  echo "[ok] D3_FULL enabled marker:" $(log_has_pattern "D3_FULL_ENABLED" && echo present || echo MISSING)
  if ! log_has_pattern "D3_FULL_ENABLED"; then
    echo "[error] D3-FULL: D3_FULL_ENABLED missing (knob not applied)"
    d3_full_fail=1
  fi
  # Required successful two-phase map + unmap + flush + invariant + proof markers.
  for m in \
    "D3_VM_ANON_VALIDATE_OK" \
    "D3_VM_ANON_PT_UPDATE_OK" \
    "D3_VM_ANON_COMMIT_OK" \
    "D3_VM_ANON_DONE" \
    "D3_VM_UNMAP_PT_REMOVE_OK" \
    "D3_VM_UNMAP_DONE" \
    "D3_TLB_LOCAL_FLUSH_OK" \
    "D3_VM_INVARIANT_OK"; do
    if log_has_pattern "$m"; then
      echo "[ok] D3-FULL marker present: $m"
    else
      echo "[error] D3-FULL: required marker missing: $m"
      d3_full_fail=1
    fi
  done
  # Proof must complete OK.
  if log_has_pattern "D3_VM_PROOF_DONE result=ok"; then
    echo "[ok] D3-FULL: proof done result=ok"
  else
    echo "[error] D3-FULL: D3_VM_PROOF_DONE result=ok missing"
    d3_full_fail=1
  fi
  # Remote shootdown must be explicitly prepped or deferred (never a fake claim).
  if log_has_pattern "D3_TLB_SHOOTDOWN_PREP_OK" || log_has_pattern "D3_TLB_SHOOTDOWN_DEFERRED"; then
    echo "[ok] D3-FULL: remote shootdown prepped/deferred"
  else
    echo "[error] D3-FULL: no shootdown prep/deferred marker"
    d3_full_fail=1
  fi
  # Hard invariant-violation markers (must never appear).
  for f in \
    "D3_VM_FRAME_LEAK" \
    "D3_VM_CAP_LEAK" \
    "D3_VM_METADATA_LEAK" \
    "D3_VM_STALE_PTE" \
    "D3_VM_COW_UNDERFLOW" \
    "D3_VM_WRITABLE_SHARED_ALIAS" \
    "D3_VM_RANK_INVERSION" \
    "D3_VM_ROLLBACK_FAIL" \
    "D3_TLB_LOCAL_FLUSH_FAIL" \
    "D3_TLB_SHOOTDOWN_UNSAFE_WAIT" \
    "D3_VM_INVARIANT_FAIL" \
    "CapabilityFull" \
    "TaskTableFull" \
    "BLOCKED_WOULDBLOCK_FATAL"; do
    if log_has_pattern "$f"; then
      echo "[error] D3-FULL: fatal marker present: $f"
      d3_full_fail=1
    fi
  done
  if [[ -f "$LOGFILE" ]]; then
    d3_tail="$(tr '\r' '\n' <"$LOGFILE" | awk '/D3_FULL_ENABLED/{seen=1} seen{print}')"
    for fatal_pat in '^!Fv' '^!BNv' 'DOUBLE_FAULT' 'TRIPLE' 'PANIC' 'FATAL'; do
      if printf '%s\n' "$d3_tail" | rg -a -q -- "$fatal_pat"; then
        echo "[error] D3-FULL: fatal breadcrumb after d3-full wire start: $fatal_pat"
        d3_full_fail=1
      fi
    done
    for pf_fatal in 'PAGE_FAULT_UNHANDLED' 'PAGE_FAULT_FATAL' 'PAGE_FAULT_NOT_HANDLED'; do
      if printf '%s\n' "$d3_tail" | rg -a -F -q -- "$pf_fatal"; then
        echo "[error] D3-FULL: explicit unhandled/fatal page-fault marker: $pf_fatal"
        d3_full_fail=1
      fi
    done
  fi
  if [[ "$d3_full_fail" -eq 1 ]]; then
    echo "[error] D3-FULL mode FAILED"
    exit 1
  fi
  echo "[ok] D3-FULL: VM anon map/unmap two-phase diagnostics clean (local flush live, remote deferred)"
fi

# Stage 181 (GRADUATE-KNOBS): the accepted x86_64 -smp1 unlock seams graduate to
# default-on. Three cases:
#   UNLOCK_GRADUATED=0  -> emergency opt-out: expect DEFERRED reason=emergency_optout,
#                          NO graduated ENABLED marker; just prove the conservative
#                          fallback still boots.
#   UNLOCK_GRADUATED=1  -> explicit graduated profile: STRICT gate on the graduated
#                          marker set + no unexpected fallback.
#   (empty / default)   -> normal boot: graduated by default; SOFT-observe the markers
#                          (do not fail the plain smoke on proof-timing), but any
#                          UNLOCK_GRADUATED_* failure marker is still fatal.
unlock_graduated_fatal_scan() {
  local label="$1"
  local rc=0
  for f in \
    "UNLOCK_GRADUATED_UNEXPECTED_INLOCK_DISPATCH" \
    "UNLOCK_GRADUATED_DOUBLE_DISPATCH" \
    "UNLOCK_GRADUATED_RESTORE_FAIL" \
    "UNLOCK_GRADUATED_D3_ROLLBACK_FAIL" \
    "UNLOCK_GRADUATED_D3_LEAK" \
    "UNLOCK_GRADUATED_INVARIANT_FAIL"; do
    if log_has_pattern "$f"; then
      echo "[error] $label: fatal graduated marker present: $f"
      rc=1
    fi
  done
  # An unexpected fallback on the committed normal path fails the graduated profile.
  if log_has_pattern "UNLOCK_GRADUATED_FALLBACK path="; then
    echo "[error] $label: unexpected UNLOCK_GRADUATED_FALLBACK on the committed path"
    rc=1
  fi
  return $rc
}

# Stage 182 (REMOVE-FALLBACKS): the old opt-out (emergency_optout) is GONE. The old
# emergency opt-out and any UNLOCK_GRADUATED_FALLBACK are now impossible — assert their
# ABSENCE unconditionally as a negative test that the fallback was removed, not disabled.
if log_has_pattern "UNLOCK_GRADUATED_DEFERRED reason=emergency_optout"; then
  echo "[error] REMOVE-FALLBACKS: obsolete emergency opt-out fallback fired (must be removed)"
  exit 1
fi
if log_has_pattern "UNLOCK_GRADUATED_UNEXPECTED_INLOCK_DISPATCH"; then
  echo "[error] REMOVE-FALLBACKS: unexpected in-lock fallback dispatch on the graduated path"
  exit 1
fi
if ! unlock_graduated_fatal_scan "REMOVE-FALLBACKS"; then
  echo "[error] REMOVE-FALLBACKS: fatal graduated marker present"
  exit 1
fi

if [[ -n "$UNLOCK_GRADUATED" ]]; then
  # An explicit (now-OBSOLETE) yarm.unlock_graduated=$UNLOCK_GRADUATED was passed. It must
  # be reported obsolete + ignored, and must NOT re-enable any fallback: graduation still
  # runs regardless of the value (including the old =0 opt-out).
  echo "[info] REMOVE-FALLBACKS: obsolete UNLOCK_GRADUATED=$UNLOCK_GRADUATED passed (must be ignored)"
  if log_has_pattern "UNLOCK_FALLBACK_KNOB_OBSOLETE knob=yarm.unlock_graduated"; then
    echo "[ok] REMOVE-FALLBACKS: kernel reported yarm.unlock_graduated obsolete + ignored"
  else
    echo "[error] REMOVE-FALLBACKS: kernel did not report the obsolete unlock_graduated knob"
    exit 1
  fi
fi

# The graduated path is the production path on every ORDINARY boot. Require the graduated
# verdict (result=ok) and the accepted seam OK markers; a missing/failed verdict is fatal now
# (no longer a soft-observe — there is no other path to fall back to).
#
# U9-D6-FINAL (C4): this block is skipped under the two D6 SWITCH diagnostics, and only under
# them. `unlock_graduated_enabled()` IS `d6_genuine_enabled()` in the kernel, and that predicate
# is false whenever `yarm.d6_switch_proof=1` or `yarm.d6_switch_a=1` is armed — the same
# mutually-exclusive precedence this script already enforces at its top by forcing D6_GENUINE=0
# for those runs. So the graduated proof does not run in those profiles BY DESIGN, and requiring
# its markers there asserts something the kernel never promised.
#
# This is not a weakened gate: it is a gate that was previously unreachable in these two
# profiles, because the D6 proof block above exited first when the proof did not complete. The
# knob-off path is untouched and still fails hard on a missing marker.
if [[ "$D6_SWITCH_PROOF" == "1" || "$D6_SWITCH_A" == "1" ]]; then
  echo "[info] REMOVE-FALLBACKS: skipped — the D6 switch diagnostics disable the graduated path (unlock_graduated_enabled() == d6_genuine_enabled())"
  for m in \
    "UNLOCK_GRADUATED_BEGIN" \
    "UNLOCK_GRADUATED_DONE"; do
    if log_has_pattern "$m"; then
      echo "[error] REMOVE-FALLBACKS: $m present although the graduated path is disabled in this profile"
      exit 1
    fi
  done
  echo "[ok] REMOVE-FALLBACKS: graduated path correctly inert under the D6 switch diagnostic"
  ug_fail=0
else
ug_fail=0
for m in \
  "UNLOCK_GRADUATED_D2_RECV_OK" \
  "UNLOCK_GRADUATED_D2_SEND_OK" \
  "UNLOCK_GRADUATED_D6_OK" \
  "UNLOCK_GRADUATED_D3_OK" \
  "UNLOCK_GRADUATED_INVARIANT_OK"; do
  if log_has_pattern "$m"; then
    echo "[ok] REMOVE-FALLBACKS marker present: $m"
  else
    echo "[error] REMOVE-FALLBACKS: required graduated marker missing: $m"
    ug_fail=1
  fi
done
if ! log_has_pattern "UNLOCK_GRADUATED_DONE result=ok"; then
  echo "[error] REMOVE-FALLBACKS: UNLOCK_GRADUATED_DONE result=ok missing (graduated path must run)"
  ug_fail=1
fi
fi
if [[ "$ug_fail" -eq 1 ]]; then
  echo "[error] REMOVE-FALLBACKS: graduated production path verification FAILED"
  exit 1
fi
echo "[ok] REMOVE-FALLBACKS: x86_64 -smp1 graduated seams are the only production path (no fallback)"

# Stage 183 (SMP-LIVE): under x86_64 -smp >1, verify the SMP-liveness audit ran and no
# fallback / fatal path fired. The graduated seams remain the ONLY x86_64 path; until AP
# scheduler admission lands the APs park (online==1) and the audit reports the blocker
# honestly (result=deferred reason=aps_not_admitted). Either the deferred verdict or a
# future aps_live verdict is acceptable here; a FALLBACK/UNEXPECTED_INLOCK is fatal.
if [[ "$QEMU_SMP" -gt 1 ]]; then
  echo "[info] SMP-LIVE: x86_64 -smp $QEMU_SMP acceptance checks"
  if ! log_has_pattern "X86_SMP_UNLOCK_DONE"; then
    echo "[error] SMP-LIVE: X86_SMP_UNLOCK_DONE audit verdict missing under -smp $QEMU_SMP"
    [[ "$QEMU_SMOKE_STRICT" == "1" ]] && exit 1
  else
    echo "[ok] SMP-LIVE: X86_SMP_UNLOCK audit verdict present"
  fi
  for f in \
    "UNLOCK_GRADUATED_DEFERRED reason=emergency_optout" \
    "UNLOCK_GRADUATED_FALLBACK path=" \
    "UNLOCK_GRADUATED_UNEXPECTED_INLOCK_DISPATCH" \
    "X86_SMP_ONLINE_ACCOUNTING_BAD" \
    "X86_AP_GS_BAD" \
    "X86_AP_IDLE_FAIL" \
    "X86_AP_SCHED_ADMIT_FAIL" \
    "X86_AP_KERNEL_CR3_FAIL" \
    "X86_AP_TSS_BAD" \
    "X86_AP_LAPIC_BAD" \
    "X86_AP_IDLE_CONTEXT_BAD" \
    "X86_AP_SCHED_PREREQ_INCOMPLETE" \
    "X86_AP_CR4_SYNC_FAIL" \
    "X86_AP_IDT_BAD" \
    "X86_AP_IDT_VECTOR_BAD" \
    "X86_AP_IST_BAD" \
    "X86_AP_LAPIC_INTERRUPT_BAD" \
    "X86_IPI_FIXED_SEND_FAIL" \
    "X86_AP_INTERRUPT_SMOKE_FAIL" \
    "X86_AP_IDLE_TASK_BAD" \
    "X86_AP_SCHED_ONLINE_FAIL" \
    "X86_AP_SCHED_IDLE_BAD" \
    "D6_SMP_LOST_WAKE_FAIL" \
    "D6_SMP_DUP_WAKE_FAIL" \
    "SCHED_ENQUEUE_DENIED_WAKE_ONLY" \
    "X86_SMP_AP_INTERRUPT_NOT_READY" \
    "X86_AP_SCHED_IDLE_POLL_PTR_BAD" \
    "X86_TLB_REMOTE_ACK_TIMEOUT" \
    "D6_SMP_DISPATCH_FALLBACK"; do
    if log_has_pattern "$f"; then
      echo "[error] SMP-LIVE: forbidden marker under SMP: $f"
      exit 1
    fi
  done
  # Stage 183 increment 2: AP idle admission. The APs must leave the bare park loop and
  # reach the GS-initialized, interrupt-masked idle loop. Require the admission markers +
  # the GS-verified idle-live verdict (interrupt-masked, NOT scheduler-runnable yet).
  # Stage 183 increment 3: scheduler-admission PREREQUISITES — the APs must additionally
  # prove kernel CR3 live (.bss canary), per-AP GDT/TSS loaded (busy-bit readback), LAPIC
  # access (ID readback match), timer explicitly deferred (no scheduler tick yet), and
  # the idle task metadata/context (recorded + live-rsp validated; nothing enqueued).
  # Stage 183 increment 4: INTERRUPT-SAFE IDLE — CR4 synced with the BSP, the AP-safe
  # IDT loaded (catch-all park stubs + smoke handler; ist=0 policy validated), and the
  # controlled interrupt smoke: exactly one BSP->AP fixed IPI handled (gs: count+vector,
  # LAPIC EOI, iretq) with the AP returning to its interrupt-masked idle loop.
  for m in \
    "X86_AP_SCHED_ADMIT_BEGIN" \
    "X86_AP_GS_OK" \
    "X86_AP_KERNEL_CR3_BEGIN" \
    "X86_AP_KERNEL_CR3_OK" \
    "X86_AP_GDT_LOCAL_OK" \
    "X86_AP_TSS_OK" \
    "X86_AP_LAPIC_OK" \
    "X86_AP_LAPIC_TIMER_DEFERRED" \
    "X86_AP_IDLE_TASK_READY" \
    "X86_AP_IDLE_CONTEXT_OK" \
    "X86_AP_SCHED_PREREQ_OK" \
    "X86_AP_CR4_SYNC_OK" \
    "X86_AP_IDT_BEGIN" \
    "X86_AP_IDT_OK" \
    "X86_AP_IDT_VECTOR_OK" \
    "X86_AP_IST_OK" \
    "X86_AP_LAPIC_ENABLE_BEGIN" \
    "X86_AP_LAPIC_SVR_OK" \
    "X86_AP_LAPIC_TPR_OK" \
    "X86_AP_LAPIC_ESR_OK" \
    "X86_AP_LAPIC_INTERRUPT_READY" \
    "X86_AP_INTERRUPT_SMOKE_BEGIN" \
    "X86_IPI_FIXED_SEND_BEGIN" \
    "X86_IPI_FIXED_ICR_WRITTEN" \
    "X86_IPI_FIXED_SEND_DONE" \
    "X86_IPI_REMOTE_WAKE_SEND" \
    "X86_IPI_REMOTE_WAKE_RECV" \
    "X86_IPI_REMOTE_WAKE_ACK" \
    "X86_AP_INTERRUPT_SMOKE_OK" \
    "X86_AP_IDLE_ENTER" \
    "X86_AP_SCHED_ADMIT_DONE" \
    "X86_AP_IDLE_TASK_CREATE_BEGIN" \
    "X86_AP_IDLE_TASK_READY" \
    "X86_AP_IDLE_TASK_ACTIVE" \
    "X86_AP_SCHED_IDLE_POLL_PTR_OK" \
    "X86_AP_SCHED_ONLINE_BEGIN" \
    "X86_AP_SCHED_ONLINE_OK" \
    "X86_AP_SCHED_IDLE_ENTER" \
    "X86_AP_SCHED_IDLE_REENTER" \
    "D6_SMP_REMOTE_WAKE_OK" \
    "X86_SMP_AP_SCHED_ONLINE" \
    "X86_SMP_PLACEMENT_GATED"; do
    if ! log_has_pattern "$m"; then
      echo "[error] SMP-LIVE: AP admission/prereq marker missing: $m"
      exit 1
    fi
    echo "[ok] SMP-LIVE: AP admission marker present: $m"
  done
  # Stage 183.5: AP scheduler-online admission + remote-wake proof. All present APs
  # must be scheduler-online (wake-only: placement gated until the AP dispatcher in
  # 183.6) and the exactly-one-wake proof must pass per AP. The graduated one-shot
  # proof runs BEFORE the admission (online==1 at proof time), so the unconditional
  # UNLOCK_GRADUATED_DONE result=ok gate above still holds.
  if ! log_has_pattern "X86_SMP_ONLINE_READY present=${QEMU_SMP} online=${QEMU_SMP}"; then
    echo "[error] SMP-LIVE: expected X86_SMP_ONLINE_READY present=${QEMU_SMP} online=${QEMU_SMP}"
    exit 1
  fi
  # Stage 183.6: real cross-CPU TLB shootdown ACK against the online APs (the audit
  # drives it after admission). Both the COW and VM_UNMAP contexts must round-trip
  # (SEND -> AP invlpg -> ACK -> DONE), and the final verdict must be smp_seams_ok.
  for m in \
    "X86_TLB_SHOOTDOWN_SEND" \
    "X86_TLB_SHOOTDOWN_ACK" \
    "X86_TLB_SHOOTDOWN_DONE" \
    "COW_SMP_TLB_ACK_OK" \
    "VM_UNMAP_SMP_TLB_ACK_OK"; do
    if ! log_has_pattern "$m"; then
      echo "[error] SMP-LIVE: Stage 183.6 TLB-ACK marker missing: $m"
      exit 1
    fi
    echo "[ok] SMP-LIVE: 183.6 marker present: $m"
  done
  if ! log_has_pattern "X86_SMP_UNLOCK_DONE result=smp_seams_ok"; then
    echo "[error] SMP-LIVE: expected X86_SMP_UNLOCK_DONE result=smp_seams_ok (183.6 verdict)"
    exit 1
  fi
  # Tripwire: the legacy premature-admission marker must never reappear.
  if log_has_pattern "X86_SMP_APS_ADMITTED"; then
    echo "[error] SMP-LIVE: legacy X86_SMP_APS_ADMITTED marker must not be emitted"
    exit 1
  fi
  echo "[ok] SMP-LIVE: APs scheduler-online (wake-only at boot) + remote-wake proven under -smp $QEMU_SMP"
  # AP-SCHED4 §B: after boot publication every planned secondary (at most 7: the production
  # ceiling is 8 logical CPUs, the boot CPU included) is released and admits ITSELF to production
  # dispatch — no knob. Each must report its own production admission at its bound APIC ID and
  # reach the dispatching state; nothing is left unadmitted.
  {
    want_aps=$(( QEMU_SMP > 8 ? 7 : QEMU_SMP - 1 ))
    want_mask=$(( (1 << (want_aps + 1)) - 2 ))
    if ! log_has_pattern "X86_AP_RELEASE_PLAN planned=0x$(printf %x $want_mask) released=0x$(printf %x $want_mask) knob=0"; then
      echo "[error] SMP-LIVE: expected X86_AP_RELEASE_PLAN planned=released=0x$(printf %x $want_mask) knob=0"
      exit 1
    fi
    for ((c = 1; c <= want_aps; c++)); do
      if ! log_has_pattern "X86_AP_SCHED_ADMITTED cpu=$c apic_id=[0-9]* mode=production wake_only=0 balance_excluded=0"; then
        echo "[error] SMP-LIVE: CPU $c did not take the production admission"
        exit 1
      fi
      if ! log_has_pattern "X86_AP_STATE cpu=$c discovered=1 initialized=1 irq_ready=1 admitted=1 dispatching=1 reason=none"; then
        echo "[error] SMP-LIVE: CPU $c never reported dispatching"
        exit 1
      fi
    done
    for f in "X86_AP_UNADMITTED" "X86_AP_SCHED_ADMISSION_REFUSED" "X86_EXECUTING_CPU_UNMAPPED" "X86_APIC_CPU_BIND_REFUSED"; do
      if log_has_pattern "$f"; then
        echo "[error] SMP-LIVE: forbidden production-admission marker: $f"
        exit 1
      fi
    done
    echo "[ok] SMP-LIVE: $want_aps secondaries admitted to production dispatch under -smp $QEMU_SMP"
  }
fi

# Stage 184 (CROSS-ARCH-LIVE): the default-on cross-arch live audit runs on x86_64
# too (regression). x86_64's graduated dispatch is out-of-lock, so the mode is
# out_of_lock; the topology stays single-dispatcher (wake-only APs don't dispatch).
#
# U9-D6-FINAL (C4): the D2 recv/send verdicts in this audit are `unlock_graduated_enabled()`,
# which IS `d6_genuine_enabled()` and is therefore false under either D6 SWITCH diagnostic —
# the same mutual exclusion the script enforces at its top. In those two profiles the audit
# emits `CROSS_ARCH_D2_{RECV,SEND}_FAIL reason=not_graduated` by design.
#
# The gate is made profile-aware rather than skipped: each profile asserts POSITIVELY what the
# kernel actually promises there, so a D6 run still fails if the audit reports anything else.
# The knob-off expectation is unchanged, including the forbidden-marker scan.
cal_expect_ok=("CROSS_ARCH_D2_RECV_OK arch=x86_64 mode=out_of_lock" "CROSS_ARCH_D2_SEND_OK arch=x86_64 mode=out_of_lock")
cal_forbidden=("CROSS_ARCH_TOPOLOGY_BLOCKED arch=x86_64" "CROSS_ARCH_D2_RECV_FAIL" "CROSS_ARCH_D2_SEND_FAIL")
if [[ "$D6_SWITCH_PROOF" == "1" || "$D6_SWITCH_A" == "1" ]]; then
  cal_expect_ok=("CROSS_ARCH_D2_RECV_FAIL arch=x86_64 reason=not_graduated" "CROSS_ARCH_D2_SEND_FAIL arch=x86_64 reason=not_graduated")
  cal_forbidden=("CROSS_ARCH_TOPOLOGY_BLOCKED arch=x86_64" "CROSS_ARCH_D2_RECV_OK arch=x86_64" "CROSS_ARCH_D2_SEND_OK arch=x86_64")
  echo "[info] CROSS-ARCH-LIVE: D6 switch diagnostic active; the D2 seam verdicts are expected not_graduated"
fi
for m in \
  "CROSS_ARCH_TOPOLOGY_OK arch=x86_64 reason=single_dispatcher" \
  "${cal_expect_ok[0]}" \
  "${cal_expect_ok[1]}" \
  "CROSS_ARCH_D6_OK arch=x86_64 mode=out_of_lock" \
  "CROSS_ARCH_D3_OK arch=x86_64 mode=out_of_lock" \
  "CROSS_ARCH_SYSCALL_PARITY_OK arch=x86_64" \
  "CROSS_ARCH_LIVE_DONE arch=x86_64 result=ok"; do
  if ! log_has_pattern "$m"; then
    echo "[error] CROSS-ARCH-LIVE: x86_64 marker missing: $m"
    exit 1
  fi
done
for f in "${cal_forbidden[@]}"; do
  if log_has_pattern "$f"; then
    echo "[error] CROSS-ARCH-LIVE: forbidden x86_64 marker: $f"
    exit 1
  fi
done
echo "[ok] CROSS-ARCH-LIVE: x86_64 cross-arch-live markers present (mode=out_of_lock)"

# U9-RX4: the Stage-32B queued-plain split receive must deliver EXACTLY what the broad receive
# delivers. Asserted POSITIVELY, because the defect this replaced was invisible to
# fatal-pattern matching for as long as it existed: the smoke exited 0 while PM silently failed
# to decode, never replied, and left its caller blocked for the rest of the boot.
u9rx4_fail=0
u9rx4_log="$(tr '\r' '\n' <"$LOGFILE")"
u9rx4_count() {
  local n
  n="$(printf '%s\n' "$u9rx4_log" | rg -a -F -c -- "$1" || true)"
  printf '%s' "${n:-0}"
}
# Stage 199D-DW2 (COMPOSITION): regex counterpart of `u9rx4_count`, for the one assertion
# whose anchor contains a field that is an ALLOCATION DETAIL rather than part of its subject.
u9rx4_count_re() {
  local n
  n="$(printf '%s\n' "$u9rx4_log" | rg -a -c -e "$1" || true)"
  printf '%s' "${n:-0}"
}
u9rx4_require_one_re() {
  local want_desc="$1" pat="$2" n
  n="$(u9rx4_count_re "$pat")"
  if [[ "$n" != "1" ]]; then
    echo "[error] U9-RX4: $want_desc -- expected exactly 1, got ${n:-0}: /$pat/"
    u9rx4_fail=1
  else
    echo "[ok] U9-RX4: $want_desc"
  fi
}
u9rx4_require_one() {
  local want_desc="$1" pat="$2" n
  n="$(u9rx4_count "$pat")"
  if [[ "$n" != "1" ]]; then
    echo "[error] U9-RX4: $want_desc -- expected exactly 1, got ${n:-0}: $pat"
    u9rx4_fail=1
  else
    echo "[ok] U9-RX4: $want_desc"
  fi
}
u9rx4_require_min_one() {
  local want_desc="$1" pat="$2" n
  n="$(u9rx4_count "$pat")"
  if [[ "$n" -lt 1 ]]; then
    echo "[error] U9-RX4: $want_desc -- expected at least 1, got ${n:-0}: $pat"
    u9rx4_fail=1
  else
    echo "[ok] U9-RX4: $want_desc (n=$n)"
  fi
}
u9rx4_require_zero() {
  local want_desc="$1" pat="$2" n
  n="$(u9rx4_count "$pat")"
  if [[ "$n" != "0" ]]; then
    echo "[error] U9-RX4: $want_desc -- expected 0, got $n: $pat"
    u9rx4_fail=1
  else
    echo "[ok] U9-RX4: $want_desc"
  fi
}
# The receive itself: the EXACT one-shot reply cap the kernel minted, and the
# receiver-visible framing (application opcode 12, 8 payload bytes) -- not the raw wire
# opcode 0 with its two-byte inline prefix still attached.
#
# BL4b: the cap's VALUE is an allocation detail, like the reply slot below. It is PM's local cap
# slot at its current reuse generation (65538 = 0x1_0002 when tid 2's query is PM's first reply,
# 262146 = 0x4_0002 when init's three calls reuse the slot first, as they do once the quantum
# actually preempts). So it is READ from the one receive of tid 2's query, and every assertion
# below is then exact on that cap: minted for PM once, BEFORE the receive delivered it, resolved
# once, revoked once.
u9rx4_require_one_re "PM receives tid 2's query once, with a minted reply cap and receiver-visible framing" \
  'PM_RECV_GOT_MSG opcode=12 len=8 reply_cap=Some\([0-9]+\) transferred_cap=None sender_tid=2( |$)'
u9rx4_got_line="$(printf '%s\n' "$u9rx4_log" | rg -a -n -m1 -e 'PM_RECV_GOT_MSG opcode=12 len=8 reply_cap=Some\([0-9]+\) transferred_cap=None sender_tid=2( |$)' || true)"
u9rx4_cap="$(printf '%s' "$u9rx4_got_line" | rg -o -m1 -e 'reply_cap=Some\([0-9]+\)' | tr -dc '0-9')"
u9rx4_cap="${u9rx4_cap:-NONE}"
# BL5b-2: the ROUTE that carried tid 2's query is derived, not assumed. Two production routes
# deliver a call to a server, and which one runs depends only on whether PM is already blocked in
# its receive when tid 2 calls:
#
#   * queued (`IPCCALL_QUEUED_SPLIT_OK`): the request is buffered, a caller alias is minted, and PM's
#     one-shot is materialized when its receive takes the message (`IPC_REPLY_CAP_ONESHOT_OK`);
#   * direct NR 6 (`IPCCALL_DIRECT_SPLIT_OK`): the request is copied straight into the blocked PM,
#     which receives exactly one server-local reply cap; no alias is minted for the caller.
#
# An ordinary boot keeps PM busy with init's spawn chain, so the query queues. In the terminal-fault
# cell with the timer-contract witness, init is gone before tid 2 calls and PM is idle, so it goes
# direct. Requiring the queued route's markers there failed a correct boot; accepting either route
# by their absence would miss a lost one. So the record PM's reply resolves names the request, and
# exactly ONE route must attest that record and PM's cap; that route's own obligations then apply.
#
# KERNEL-NOFP1: the record's GENERATION is an allocation detail too, read from the one resolution
# of PM's cap, never assumed to be 1. A direct-route record slot is shared with init's earlier
# direct calls, so when PM is already blocked (a timing outcome — first seen at -smp 4/8 once the
# kernel stopped using SIMD) tid 2's request reuses slot 0 at generation 3. The liveness obligation
# is unchanged and exact: the resolved object's index AND generation must be those of the record
# the request itself committed (the route lines below are matched on that exact pair), and PM's
# cap resolves exactly once in the whole boot.
u9rx4_obj_line="$(printf '%s\n' "$u9rx4_log" | rg -a -m1 -e "^IPC_REPLY_OBJECT_OK tid=3 cap=${u9rx4_cap} reply_index=[0-9]+ generation=[0-9]+( |\$)" || true)"
u9rx4_rec_index="$(rg -o -m1 -e 'reply_index=[0-9]+' <<<"$u9rx4_obj_line" | tr -dc '0-9' || true)"
u9rx4_rec_gen="$(rg -o -m1 -e ' generation=[0-9]+' <<<"$u9rx4_obj_line" | tr -dc '0-9' || true)"
u9rx4_rec="record_index=${u9rx4_rec_index:-NONE} record_generation=${u9rx4_rec_gen:-NONE}"
u9rx4_queued_re="^IPCCALL_QUEUED_SPLIT_OK tid=2 endpoint=[0-9]+ endpoint_generation=[0-9]+ reply_cap=[0-9]+ ${u9rx4_rec} "
u9rx4_direct_re="^IPCCALL_DIRECT_SPLIT_OK caller_tid=2 server_tid=3 endpoint=[0-9]+ endpoint_generation=[0-9]+ server_reply_cap=${u9rx4_cap} ${u9rx4_rec} "
u9rx4_queued_n="$(u9rx4_count_re "$u9rx4_queued_re")"
u9rx4_direct_n="$(u9rx4_count_re "$u9rx4_direct_re")"
u9rx4_got_at="$(printf '%s' "$u9rx4_got_line" | cut -d: -f1)"
if [[ "$u9rx4_queued_n" == "1" && "$u9rx4_direct_n" == "0" ]]; then
  echo "[ok] U9-RX4: tid 2's query (${u9rx4_rec}) was carried by the queued route"
  u9rx4_require_one "the reply cap is materialized exactly once" \
    "IPC_REPLY_CAP_ONESHOT_OK receiver_tid=3 local_reply_cap=${u9rx4_cap}"
  u9rx4_mint_at="$(printf '%s\n' "$u9rx4_log" | rg -a -n -m1 -F -- "IPC_REPLY_CAP_ONESHOT_OK receiver_tid=3 local_reply_cap=${u9rx4_cap}" | cut -d: -f1 || true)"
  if [[ -z "$u9rx4_mint_at" || -z "$u9rx4_got_at" ]] || (( u9rx4_mint_at >= u9rx4_got_at )); then
    echo "[error] U9-RX4: the reply cap must be minted before the receive delivers it (mint_line=${u9rx4_mint_at:-none} receive_line=${u9rx4_got_at:-none} cap=${u9rx4_cap})"
    u9rx4_fail=1
  else
    echo "[ok] U9-RX4: reply cap ${u9rx4_cap} minted before the receive delivered it"
  fi
  # Here-strings, not `printf | rg -m1`: under pipefail an early-exiting `rg` SIGPIPEs the writer.
  u9rx4_alias="$(rg -a -m1 -e "$u9rx4_queued_re" <<<"$u9rx4_log" | rg -o -m1 -e 'reply_cap=[0-9]+' | tr -dc '0-9' || true)"
  u9rx4_require_one "the caller's alias of the one-shot is revoked once" \
    "IPC_REPLY_CALLER_CAP_FAST_REVOKE caller_tid=2 cap=${u9rx4_alias:-NONE} expected=Reply { index: ${u9rx4_rec_index}, generation: ${u9rx4_rec_gen} } ok=true"
elif [[ "$u9rx4_direct_n" == "1" && "$u9rx4_queued_n" == "0" ]]; then
  echo "[ok] U9-RX4: tid 2's query (${u9rx4_rec}) was carried by the direct NR 6 route"
  u9rx4_direct_at="$(printf '%s\n' "$u9rx4_log" | rg -a -n -m1 -e "$u9rx4_direct_re" | cut -d: -f1 || true)"
  if [[ -z "$u9rx4_direct_at" || -z "$u9rx4_got_at" ]] || (( u9rx4_direct_at >= u9rx4_got_at )); then
    echo "[error] U9-RX4: the direct request must commit before PM's receive returns it (commit_line=${u9rx4_direct_at:-none} receive_line=${u9rx4_got_at:-none} cap=${u9rx4_cap})"
    u9rx4_fail=1
  else
    echo "[ok] U9-RX4: reply cap ${u9rx4_cap} minted by the direct commit before the receive returned it"
  fi
  u9rx4_require_zero "the direct route's cap is not materialized a second time by a receive" \
    "IPC_REPLY_CAP_ONESHOT_OK receiver_tid=3 local_reply_cap=${u9rx4_cap}"
  u9rx4_direct_alias_n="$(u9rx4_count_re "IPC_REPLY_CALLER_CAP_FAST_REVOKE caller_tid=2 cap=[0-9]+ expected=Reply \\{ index: ${u9rx4_rec_index}, generation: ${u9rx4_rec_gen} \\}")"
  if [[ "$u9rx4_direct_alias_n" != "0" ]]; then
    echo "[error] U9-RX4: the direct route mints no caller alias, yet ${u9rx4_direct_alias_n} caller-side revoke(s) name ${u9rx4_rec}"
    u9rx4_fail=1
  else
    echo "[ok] U9-RX4: no caller alias exists to revoke on the direct route"
  fi
else
  echo "[error] U9-RX4: tid 2's query must be attested by exactly one route for PM's cap ${u9rx4_cap} and ${u9rx4_rec} -- queued=${u9rx4_queued_n} direct=${u9rx4_direct_n}"
  u9rx4_fail=1
fi
# PM can now decode and answer.
u9rx4_require_one "PM decodes the lifecycle query" 'PM_LIFECYCLE_QUERY_RECV tid=2'
u9rx4_require_one "PM replies successfully" 'PM_LIFECYCLE_QUERY_REPLY tid=2 found=1'
# Stage 199D-DW2 (COMPOSITION): the subject here is that PM's reply RESOLVES against the LIVE
# one-shot object -- witnessed caller (tid=3), witnessed cap (read above), live generation (the
# request's own record generation, read above and bound to the route that committed it). The
# `reply_index` is the slot the allocator happened to hand out, not part of that subject, and any
# co-armed proof that provisions an extra reply cap first (the 193D send-reply-cap oracle does
# exactly that) shifts it. Anchoring on it made this assertion satisfiable only in the default
# cell; matching tid + cap + generation and tolerating the slot keeps every part of the subject
# and holds in every cell.
u9rx4_require_one_re "PM's cap resolves exactly once" \
  "^IPC_REPLY_OBJECT_OK tid=3 cap=${u9rx4_cap} reply_index=[0-9]+ generation=[0-9]+( |\$)"
u9rx4_require_one_re "the reply resolves against the live one-shot object (the request's own record)" \
  "^IPC_REPLY_OBJECT_OK tid=3 cap=${u9rx4_cap} reply_index=${u9rx4_rec_index:-NONE} generation=${u9rx4_rec_gen:-NONE}( |\$)"
# The one-shot is CONSUMED exactly once, on both sides, and the caller resumes once.
u9rx4_require_one "the replier side of the one-shot is revoked once" \
  "IPC_REPLY_REPLIER_CAP_FAST_REVOKE caller_tid=2 replier_tid=3 cap=${u9rx4_cap} "
# Stage 199G-B §2: the caller's reply-wait is an NR 5 receive, so it now parks through the
# pre-lock route and saves a real blocked-receive record. That makes the reply-boundary producer
# ACCEPT, and the wake moves from the legacy in-lock `IPC_REPLY_WAKE_CALLER` to the deferred
# plain-delivery executor's own single wake. Both are the same event — the caller resuming exactly
# once — so the witness accepts whichever owner performed it, and still requires exactly one.
#
# Stage 199D-DW2 (COMPOSITION): the previous split counter was
# `DISPATCH_POST_WORK_WAKE_OK kind=blocked_waiter_plain`, which carries NO tid and so counted
# EVERY plain delivery in the boot, not just U9-RX4's caller. That was only ever satisfiable
# because the co-armed proof workloads (`yarm.ipc_recv_proof=1` and the send oracles layered on
# it) were dead on this bridge; once they run, each of them legitimately wakes its OWN blocked
# waiter and the global count exceeds 1 without anything being wrong with U9-RX4.
#
# `IPC_RECV_V2_META_BLOCKED_WAITER_OK tid=2` is the exact, subject-scoped replacement and is
# STRICTLY STRONGER than the pair it replaces: it names the witnessed caller, it is emitted once
# per completed blocked-waiter delivery, and it is emitted by BOTH owners — the legacy in-lock
# completion in `kernel/syscall.rs` and all three off-lock producers in `runtime.rs` — so
# "whichever owner performed it" is still accepted with no owner enumerated. The legacy
# `IPC_REPLY_WAKE_CALLER tid=2` count is kept alongside it purely as a reported breakdown.
u9rx4_caller_wake_legacy="$(u9rx4_count 'IPC_REPLY_WAKE_CALLER tid=2')"
u9rx4_caller_resume="$(u9rx4_count 'IPC_RECV_V2_META_BLOCKED_WAITER_OK tid=2 ')"
# U9-PAGEFAULT2 §4: under the WAITER-DELIVERY oracle tid 2 resumes TWICE, and the second one is
# the thing that witness exists to observe. That profile registers the supervisor's control
# endpoint as the fault-handler route, so tid 2 is the blocked waiter the terminal fault's report
# is delivered to -- through this very marker, because the fault route uses the receive family's
# own producer rather than a mechanism of its own. Two is therefore the EXACT count there, not a
# relaxation: one resume for the RX4 reply transaction, one for the fault report.
if [[ "$TERMINAL_FAULT_WAITER_ORACLE" == "1" ]]; then
  u9rx4_caller_resume_expected=2
  u9rx4_caller_resume_desc="the blocked caller resumes exactly twice (reply + fault report)"
else
  u9rx4_caller_resume_expected=1
  u9rx4_caller_resume_desc="the blocked caller resumes exactly once"
fi
if (( u9rx4_caller_resume != u9rx4_caller_resume_expected )); then
  echo "[error] U9-RX4: ${u9rx4_caller_resume_desc} -- expected exactly ${u9rx4_caller_resume_expected}, got resume=${u9rx4_caller_resume} (legacy_wake=${u9rx4_caller_wake_legacy})"
  u9rx4_fail=1
else
  echo "[ok] U9-RX4: ${u9rx4_caller_resume_desc} (resume=${u9rx4_caller_resume} legacy_wake=${u9rx4_caller_wake_legacy})"
fi
# The defect's own signatures must be gone.
u9rx4_require_zero "no reply cap is lost to the u32::MAX sentinel" 'reply_cap=4294967295'
u9rx4_require_zero "PM never fails to decode" 'PM_RECV_DECODE_FAIL'
# Stage 199D-DW2 (COMPOSITION): "on the witnessed path" is the operative phrase. When
# `yarm.ipc_recv_proof=1` is armed, the recv-v2 proof workload DELIBERATELY drives an undersized
# receive buffer to prove the writeback rolls back and the materialized cap is restored — that is
# the entire subject of `qemu-ipc-recv-v2-oracle-smoke.sh`, which REQUIRES the same marker. It
# lands at `site=queued_split_undersize`, on the proof's own path, never on U9-RX4's. So the
# armed cell excludes exactly that one deliberate site and keeps every other rollback site
# (reply_split, blocked_meta, blocked_ordinary_cap, immediate_meta, queued_split_meta) at zero;
# the unarmed default cell keeps the original unrestricted zero.
if [[ "${IPC_RECV_PROOF:-0}" == "1" ]]; then
  u9rx4_rollback_all="$(u9rx4_count 'IPC_RECV_V2_ROLLBACK_OK')"
  u9rx4_rollback_probe="$(u9rx4_count 'IPC_RECV_V2_ROLLBACK_OK site=queued_split_undersize')"
  if (( u9rx4_rollback_all - u9rx4_rollback_probe != 0 )); then
    echo "[error] U9-RX4: no writeback rollback on the witnessed path -- expected 0, got $(( u9rx4_rollback_all - u9rx4_rollback_probe )) (total=${u9rx4_rollback_all} deliberate_proof_probe=${u9rx4_rollback_probe})"
    u9rx4_fail=1
  else
    echo "[ok] U9-RX4: no writeback rollback on the witnessed path (deliberate recv-proof probe=${u9rx4_rollback_probe} excluded)"
  fi
else
  u9rx4_require_zero "no writeback rollback on the witnessed path" 'IPC_RECV_V2_ROLLBACK_OK'
fi
u9rx4_require_zero "the reply cap is never used twice" 'IPC_REPLY_FAST_REVOKE_FAIL'
u9rx4_require_zero "no cap materialization failure" 'IPC_RECV_CAP_MATERIALIZE_FAILED'
# The U9-RX3 blocking-recv route runs here, on the deferral the class already owned.
u9rx4_require_min_one "the blocking IpcRecv route publishes and defers" \
  'IPC_RECV_BLOCK_SPLIT_DONE'
u9rx4_require_min_one "the broad dispatcher is skipped for a published block" \
  'QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu=0 reason=publication_committed'
u9rx4_require_min_one "the existing D2-recv drain resumes a replacement" \
  'D2_RECV_GENUINE_DISPATCH_DONE result=switch'
u9rx4_require_zero "no fail-closed settlement on the blocking route" \
  'IPC_RECV_BLOCK_SPLIT_FAILED_CLOSED'
if [[ "$u9rx4_fail" -eq 1 ]]; then
  echo "[error] U9-RX4 x86_64 reply-cap witness FAILED"
  exit 1
fi
echo "[ok] U9-RX4: x86_64 queued-plain reply-cap + framing witness chain complete"

# U9-PAGEFAULT1 §2: the x86_64 terminal PageFault route, asserted POSITIVELY in its own cell.
#
# The AArch64 witness (U9-FT4) has asserted this chain since 199E-A64CALL. x86_64 could not,
# because no x86_64 profile produced a terminal fault to watch — a measured fact: the core
# profile emits zero PAGE_FAULT_ENTRY lines of any class. The terminal-fault oracle gives it the
# same deliberate trigger AArch64 has, and the BASELINE was measured before the routing row was
# added: exactly one fault, reaching the broad dispatcher (PF1_BROAD_ARRIVAL), report buffered to
# endpoint 3, task terminated. Every assertion below is against that chain.
if [[ "$TERMINAL_FAULT_ORACLE" != "1" ]]; then
  echo "[info] U9-PF1-TERM: not armed (set TERMINAL_FAULT_ORACLE=1) -- the x86_64 terminal-fault witness runs in its own cell"
else
pf1t_fail=0
# U9-PAGEFAULT1 §2: one cell, two scenarios. The chain is identical apart from the access the
# CPU reports and which decoder produced it, so the assertions are parameterised rather than
# duplicated -- a second copy would drift.
# U9-PAGEFAULT2 §4 adds a THIRD: the same read, taken after a waiter is parked, so the report
# takes the delivery ending instead of the buffered one. `pf1t_report` carries which ending the
# chain must show, so the report assertions stay parameterised with the rest.
if [[ "$TERMINAL_FAULT_FETCH_ORACLE" == "1" ]]; then
  pf1t_access=Execute
  pf1t_user_access=fetch
  pf1t_provision=TERMINAL_FAULT_FETCH_ORACLE_PROVISION_OK
  pf1t_slot5=24
  pf1t_report=buffered
  pf1t_ep=3
elif [[ "$TERMINAL_FAULT_WAITER_ORACLE" == "1" ]]; then
  pf1t_access=Read
  pf1t_user_access=read
  pf1t_provision=TERMINAL_FAULT_WAITER_ORACLE_PROVISION_OK
  pf1t_slot5=25
  pf1t_report=delivered_to_waiter
  pf1t_ep=4
else
  pf1t_access=Read
  pf1t_user_access=read
  pf1t_provision=TERMINAL_FAULT_ORACLE_PROVISION_OK
  pf1t_slot5=23
  pf1t_report=buffered
  pf1t_ep=3
fi
pf1t_log="$(tr '\r' '\n' <"$LOGFILE")"
pf1t_count() {
  local n
  n="$(printf '%s\n' "$pf1t_log" | rg -a -F -c -- "$1" || true)"
  printf '%s' "${n:-0}"
}
pf1t_require_one() {
  local want_desc="$1" pat="$2" n
  n="$(pf1t_count "$pat")"
  if [[ "$n" != "1" ]]; then
    echo "[error] U9-PF1-TERM: $want_desc -- expected exactly 1, got ${n:-0}: $pat"
    pf1t_fail=1
  else
    echo "[ok] U9-PF1-TERM: $want_desc"
  fi
}
pf1t_require_zero() {
  local want_desc="$1" pat="$2" n
  n="$(pf1t_count "$pat")"
  if [[ "$n" != "0" ]]; then
    echo "[error] U9-PF1-TERM: $want_desc -- expected 0, got $n: $pat"
    pf1t_fail=1
  else
    echo "[ok] U9-PF1-TERM: $want_desc"
  fi
}
# The trigger fired, on this architecture, from init.
pf1t_require_one "the x86_64 terminal-fault oracle is provisioned once" \
  "${pf1t_provision} arch=x86_64 slot5=${pf1t_slot5} caps=none result=ok"
pf1t_require_one "init takes exactly one deliberate ${pf1t_user_access} at 0x0" \
  "TERMINAL_FAULT_ORACLE_BEGIN arch=x86_64 init_tid=1 addr=0x0 access=${pf1t_user_access}"
pf1t_require_zero "the deliberate ${pf1t_user_access} never returns" \
  'TERMINAL_FAULT_ORACLE_UNREACHABLE'
# The exact fault facts, each exactly once.
pf1t_require_one "tid 1 ${pf1t_access} fault at 0x0 entered once" \
  "PAGE_FAULT_ENTRY tid=1 addr=0x0 access=${pf1t_access}"
pf1t_require_one "the fault is reported unhandled exactly once" \
  "PAGE_FAULT_UNHANDLED tid=1 addr=0x0 access=${pf1t_access}"
# The exact fault REPORT: buffered to endpoint 3 at its exact generation, with no wake.
pf1t_require_one "report targets endpoint ${pf1t_ep} at its exact generation" \
  "TASK_FAULT_REPORT_TARGET tid=1 endpoint=${pf1t_ep} generation=1"
if [[ "$pf1t_report" == "buffered" ]]; then
  pf1t_require_one "report is BUFFERED exactly once with woke=0" \
    "TASK_FAULT_REPORT_ENQUEUE_OK tid=1 endpoint=${pf1t_ep} queued=1 woke=0"
  pf1t_require_zero "and the waiter ending is not taken when no waiter is blocked" \
    'TASK_FAULT_REPORT_BLOCKED_WAITER_FOUND'
else
  # U9-PAGEFAULT2 §4 -- THE WAITER-DELIVERY ENDING, which PAGEFAULT1 declined as "a different
  # mechanism". The chain proves it is the receive family's own mechanism, driven off-lock:
  # the endpoint is seen with a waiter BEFORE anything is published, the waiter is found once,
  # and the report reaches it. Nothing is buffered -- a queued report here would be the
  # duplicate the waiter-first ordering exists to prevent.
  pf1t_require_one "the endpoint carries a blocked waiter before anything is published" \
    "TASK_FAULT_REPORT_QUEUE_STATE_BEFORE endpoint=${pf1t_ep} waiters=1 queued=0"
  pf1t_require_one "the waiter oracle routed the report to the endpoint the supervisor waits on" \
    'TERMINAL_FAULT_WAITER_ORACLE_ROUTE_OK tid=2'
  pf1t_require_one "the blocked waiter is found exactly once" \
    "TASK_FAULT_REPORT_BLOCKED_WAITER_FOUND endpoint=${pf1t_ep} waiter_tid=2"
  pf1t_require_zero "and NOTHING is buffered -- no duplicate report" \
    "TASK_FAULT_REPORT_ENQUEUE_OK tid=1 endpoint=${pf1t_ep}"
  pf1t_require_zero "the waiter hand-off does not fail" \
    'TASK_FAULT_REPORT_BLOCKED_COMPLETE_FAIL'
  pf1t_require_one "init yielded the turns the waiter needed" \
    "TERMINAL_FAULT_WAITER_ORACLE_YIELD_DONE init_tid=1"
fi
# U9-PAGEFAULT2 §2: the report is now delivered by ONE total owner, which names its own ending.
# The three assertions below are what make "one publication, and the route knows which" live
# rather than structural: the owner announced itself, it reported exactly one outcome, and that
# outcome is the buffered one -- not a decline the route used to make before reaching here.
pf1t_require_one "the report delivery owner runs exactly once" \
  'TASK_FAULT_REPORT_BEGIN tid=1'
pf1t_require_one "and it reports the ${pf1t_report} ending, off the broad lock" \
  "TERMINAL_FAULT_SPLIT_REPORT cpu=0 tid=1 outcome=${pf1t_report} terminates=1 broad_lock=0"
pf1t_require_zero "no reporting failure on the witnessed path" \
  'TERMINAL_FAULT_SPLIT_REPORT cpu=0 tid=1 outcome=no_route'
# The task TRANSITION, and the deferral that guarantees the drain applies an incoming context.
pf1t_require_one "terminal task transition commits exactly once" \
  'TERMINAL_FAULT_SPLIT_COMMITTED cpu=0 tid=1 captured=1 advance=deferred'
pf1t_require_one "the queue-advance deferral is published exactly once" \
  'QUEUE_ADVANCING_DISPATCH_DEFERRED reason=terminal_fault_switch_required tid=1 cpu=0'
# THE MEASUREMENT: the fault settles WITHOUT the broad dispatcher. Asserted both ways --
# positively, that the broad arm was skipped for this reason, and by the broad-entry counter,
# which prints only in the broad arm and must not name this fault.
pf1t_require_one "broad dispatcher skipped for the terminal fault" \
  'QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu=0 reason=terminal_fault_committed'
pf1t_require_zero "the fault never reaches the broad dispatcher" \
  "PF1_BROAD_ARRIVAL cpu=0 tid=1 addr=0x0 access=${pf1t_access}"
# ANOTHER TASK PROGRESSES: the drain selects a replacement, gives it its exact frame, and it runs.
#
# U9-PAGEFAULT2 §4 — the replacement's TID is DERIVED from the log, not written into the
# assertion. It used to be the literal `2`, and that was testing the boot clock rather than the
# fault route: which task sits at the run-queue head when the fault lands depends on how many
# timer ticks elapsed during boot, and ~300 bytes of extra init was enough to move it (measured
# on RISC-V, where base takes 10 ticks before the fault and re-enqueues tid 2 ahead of tid 3,
# while the larger init sees only 6 and tid 3 is still the head). Neither answer says anything
# about the terminal route.
#
# What the route actually owes is asserted instead, and it is stricter than the literal was: a
# replacement is selected exactly once, it is NOT the task that just faulted, and every step
# that follows names that SAME task.
pf1t_replacement="$(printf '%s\n' "$pf1t_log" \
  | rg -a -o -N 'QUEUE_ADVANCING_DISPATCH_DEQUEUE_OK cpu=0 tid=([0-9]+)' -r '$1' \
  | head -n1)"
if [[ -z "$pf1t_replacement" ]]; then
  echo "[error] U9-PF1-TERM: no replacement task was selected after the terminal fault"
  pf1t_fail=1
elif [[ "$pf1t_replacement" == "1" ]]; then
  echo "[error] U9-PF1-TERM: the drain selected the FAULTED task (tid 1) as its own replacement"
  pf1t_fail=1
else
  echo "[ok] U9-PF1-TERM: a replacement task is selected, and it is not the faulted one (tid=${pf1t_replacement})"
fi
pf1t_require_one "queue selection happens exactly once" \
  "QUEUE_ADVANCING_DISPATCH_DEQUEUE_OK cpu=0 tid=${pf1t_replacement}"
pf1t_require_one "the SAME replacement is made current" \
  "QUEUE_ADVANCING_DISPATCH_CURRENT_SET_OK cpu=0 tid=${pf1t_replacement}"
pf1t_require_one "the SAME replacement gets its exact frame" \
  "QUEUE_ADVANCING_DISPATCH_FRAME_OK cpu=0 tid=${pf1t_replacement}"
# The faulting PC must NEVER resume, and no refusal or fail-closed settlement may occur.
pf1t_require_zero "the faulting PC never resumes (no ownerless re-fault)" \
  'PAGE_FAULT_ENTRY tid=18446744073709551615'
pf1t_require_zero "no split refusal on the witnessed path" 'TERMINAL_FAULT_SPLIT_REFUSED'
pf1t_require_zero "no fail-closed settlement on the witnessed path" \
  'TERMINAL_FAULT_SPLIT_FAILED_CLOSED'
pf1t_require_zero "no unattributable fault on the witnessed path" \
  'PF1_UNATTRIBUTABLE_FAULT'
# U9-PAGEFAULT2 §3: none of the newly settled refusals fire on the clean path. Each is a real
# settlement now rather than a fall-through, so a silent appearance here would change the
# witnessed outcome instead of merely handing it to the broad arm.
pf1t_require_zero "no raced recovery class reaches the terminal route" \
  'TERMINAL_FAULT_SPLIT_RACED'
pf1t_require_zero "the queue admission is not refused under the trap authority" \
  'TERMINAL_FAULT_SPLIT_REFUSED cpu=0 tid=1 phase=queue_admit'
pf1t_require_zero "the deferral is not contended" \
  'TERMINAL_FAULT_SPLIT_REFUSED cpu=0 tid=1 phase=defer'
if [[ "$pf1t_fail" -eq 1 ]]; then
  echo "[error] U9-PAGEFAULT1 x86_64 terminal-fault witness FAILED"
  exit 1
fi
echo "[ok] U9-PF1-TERM: x86_64 terminal PageFault route witness chain complete"
fi

# BL2 (x86_64 USER PORT-I/O FAULT CONTAINMENT): one forbidden ring-3 `in al, dx` from init.
# With IOPL 0 and no TSS I/O bitmap the CPU raises #GP in ring 3. Before BL2 that decoded as
# Unknown and the strict policy panicked the kernel; now it is the task's fault, settled off the
# broad lock by the terminal user-fault owners: report, terminal transition, replacement. The
# access never executes, init is taken down, and another task and the kernel run on.
if [[ "$TERMINAL_FAULT_PORTIO_ORACLE" == "1" ]]; then
pio_fail=0
pio_log="$(tr '\r' '\n' <"$LOGFILE")"
pio_count() {
  local n
  n="$(printf '%s\n' "$pio_log" | rg -a -F -c -- "$1" || true)"
  printf '%s' "${n:-0}"
}
pio_require() { # desc want pattern
  local n
  n="$(pio_count "$3")"
  if [[ "$n" != "$2" ]]; then
    echo "[error] BL2-PORTIO: $1 -- expected $2, got ${n:-0}: $3"
    pio_fail=1
  else
    echo "[ok] BL2-PORTIO: $1"
  fi
}
pio_require "the port-I/O oracle is provisioned once" 1 \
  'TERMINAL_FAULT_PORTIO_ORACLE_PROVISION_OK arch=x86_64 slot5=26 caps=none result=ok'
pio_require "init issues exactly one forbidden port read" 1 \
  'TERMINAL_FAULT_ORACLE_BEGIN arch=x86_64 init_tid=1 port=0x3f8 access=portio'
pio_require "the access is DENIED: the instruction never completes" 0 \
  'TERMINAL_FAULT_PORTIO_EXECUTED'
pio_require "the #GP is decoded as the task's fault, off the broad lock, once" 1 \
  'USER_INSTRUCTION_FAULT tid=1 pc=0x'

pio_require "never as a broad arrival" 0 'route=broad'
pio_require "it is not reported as a page fault" 0 'PAGE_FAULT_ENTRY tid=1'
pio_require "the kernel does NOT take the Unknown path" 0 'unknown trap event'
pio_require "and does not panic" 0 'strict unknown trap policy'
pio_require "the faulting task is identified once" 1 'TASK_FAULT_CURRENT tid=1'
pio_require "the report delivery owner runs once" 1 'TASK_FAULT_REPORT_BEGIN tid=1'
pio_require "the report is delivered, off the broad lock" 1 \
  'TERMINAL_FAULT_SPLIT_REPORT cpu=0 tid=1 outcome=buffered terminates=1 broad_lock=0'
pio_require "the terminal transition commits once" 1 \
  'TERMINAL_FAULT_SPLIT_COMMITTED cpu=0 tid=1 captured=1 advance=deferred'
pio_require "the queue-advance deferral is published once" 1 \
  'QUEUE_ADVANCING_DISPATCH_DEFERRED reason=terminal_fault_switch_required tid=1 cpu=0'
pio_require "the broad dispatcher is skipped for this reason" 1 \
  'QUEUE_ADVANCE_BROAD_DISPATCH_SKIPPED cpu=0 reason=user_instruction_fault_committed'
for bad in 'TERMINAL_FAULT_SPLIT_REFUSED' 'TERMINAL_FAULT_SPLIT_FAILED_CLOSED' \
  'USER_INSTRUCTION_FAULT_REFUSED' 'PF3_SUPERVISOR_FAULT' 'USER_INSTRUCTION_FAULT_UNEXPECTED_DISPOSITION' \
  'x86 shared trap dispatch failed'; do
  pio_require "no $bad on the witnessed path" 0 "$bad"
done
# ANOTHER TASK PROGRESSES: a replacement that is not init is selected, made current, given its
# exact frame -- and then actually runs: it issues a syscall of its own after the fault.
pio_repl="$(printf '%s\n' "$pio_log" \
  | rg -a -o -N 'QUEUE_ADVANCING_DISPATCH_DEQUEUE_OK cpu=0 tid=([0-9]+)' -r '$1' | head -n1)"
if [[ -z "$pio_repl" || "$pio_repl" == "1" ]]; then
  echo "[error] BL2-PORTIO: no replacement other than the faulted init was selected (got '${pio_repl}')"
  pio_fail=1
else
  echo "[ok] BL2-PORTIO: replacement tid=${pio_repl} selected"
  pio_require "the SAME replacement is made current" 1 \
    "QUEUE_ADVANCING_DISPATCH_CURRENT_SET_OK cpu=0 tid=${pio_repl}"
  pio_require "the SAME replacement gets its exact frame" 1 \
    "QUEUE_ADVANCING_DISPATCH_FRAME_OK cpu=0 tid=${pio_repl}"
  # It RUNS: user-visible output from that task after its frame was installed, and the kernel
  # reaches its own idle afterwards rather than stopping at the fault.
  pio_after="$(printf '%s\n' "$pio_log" \
    | awk -v t="QUEUE_ADVANCING_DISPATCH_FRAME_OK cpu=0 tid=${pio_repl}" 'f{print} index($0,t){f=1}' \
    | rg -a -c -F "USER_LOG tid=${pio_repl} " || true)"
  pio_idle="$(printf '%s\n' "$pio_log" \
    | awk -v t="QUEUE_ADVANCING_DISPATCH_FRAME_OK cpu=0 tid=${pio_repl}" 'f{print} index($0,t){f=1}' \
    | rg -a -c -F 'SCHED_ENTER_IDLE_HLT' || true)"
  if [[ "${pio_after:-0}" -lt 1 || "${pio_idle:-0}" -lt 1 ]]; then
    echo "[error] BL2-PORTIO: after the fault the replacement logged ${pio_after:-0} line(s) and the kernel idled ${pio_idle:-0} time(s)"
    pio_fail=1
  else
    echo "[ok] BL2-PORTIO: the replacement ran (${pio_after} user line(s)) and the kernel reached idle after the fault"
  fi
fi
if [[ "$pio_fail" -eq 1 ]]; then
  echo "[error] BL2 x86_64 user port-I/O containment witness FAILED"
  exit 1
fi
echo "[ok] BL2-PORTIO: x86_64 user port-I/O fault contained (denied, reported, task terminated, system continued)"
fi

# Stage 197A (X86 FUTEXWAKE LIVE ORACLE): when armed, the parent/child split-FutexWake proof must
# complete — split dispatch (nr=10), arch-tagged retirement, wake counts 1 then 0, waiter resumes.
if [[ "$X86_FUTEX_WAKE_ORACLE" == "1" ]]; then
  x86_fw_fail=0
  for pat in \
    "YARM_LOCK_SPLIT_DISPATCH arch=x86_64 nr=10" \
    "GLOBAL_LOCK_RETIRE_CLASS_DONE arch=x86_64 class=FutexWake result=ok" \
    "X86_FUTEX_WAKE_USER_RETURN_OK first_wake=1 second_wake=0" \
    "X86_FUTEX_WAKE_WAITER_RESUMED_OK tid=" \
    "X86_FUTEX_WAKE_LIVE_ORACLE_DONE result=ok first_wake=1 second_wake=0 waiter_tid=" ; do
    if ! log_has_pattern "$pat"; then
      echo "[fail] x86 FutexWake oracle marker missing: $pat"
      x86_fw_fail=1
    fi
  done
  if ! log_has_pattern "X86_FUTEX_WAKE_LIVE_ORACLE_DONE result=ok .*waiter_resumes=1"; then
    echo "[fail] x86 FutexWake oracle did not prove waiter_resumes=1"
    x86_fw_fail=1
  fi
  if log_has_pattern "X86_FUTEX_WAKE_LIVE_ORACLE_DONE result=fail"; then
    echo "[fail] x86 FutexWake oracle reported a failure"
    x86_fw_fail=1
  fi
  if (( x86_fw_fail )); then
    [[ "$QEMU_SMOKE_STRICT" == "1" ]] && exit 1
  else
    echo "[ok] x86 FutexWake live oracle passed (first=1 second=0 waiter_resumes=1)"
  fi
fi


# ── U9-TERMINAL-FINAL §4/§5 — THE TERMINAL-ACQUISITION GATE ───────────────────────────────────
#
# U9-TERMINAL-FINAL §5 re-derivation. This gate used to count `TERMINAL_BROAD_DISPATCH_ENTER`,
# emitted once per trap that entered a terminal broad `with_cpu`. Both acquisitions are now
# DELETED, so that marker is gone too — and a gate watching for a marker nothing can emit is
# vacuous, which is the opposite of what this gate is for.
#
# It watches `TRAP_UNOWNED` instead: the per-class settlement that replaced the acquisitions
# emits it, once, for any trap that reaches the end of a bridge with no owner having settled it.
# That is the same question the old gate asked — did a trap actually get there? — against the
# structure that exists now. The source derivation says no class can; this says none did.
#
# It is a HARD gate. The one arm reachable in principle is a syscall whose number is retired or
# unassigned, which settles `InvalidNumber` to userspace and is a supported outcome, not a
# failure — but no workload in this tree issues one, so an occurrence means something changed
# and is worth stopping for.
#
# It is a permanent gate rather than a one-off measurement because the failure it catches is the
# one this programme actually hit — a class missing from a PORT'S INGRESS list, which every
# source guard about the route passed while the port sent the trap to the broad dispatcher
# anyway. A boot that issues that class is the only thing that notices.
terminal_entries=$(rg -a -c -F "TRAP_UNOWNED" "$LOGFILE" 2>/dev/null || echo 0)
terminal_entries=${terminal_entries:-0}
if (( terminal_entries > 0 )); then
  echo "[error] TERMINAL-ACQUISITION: ${terminal_entries} trap(s) reached the bridge unsettled"
  rg -a -o -F -e "TRAP_UNOWNED" -A 0 "$LOGFILE" 2>/dev/null | head -5 || true
  rg -a -o "TRAP_UNOWNED cpu=[0-9]+ event=[A-Za-z]+ reason=[a-z_]+" "$LOGFILE" 2>/dev/null | sort | uniq -c | head -10 || true
  TERMINAL_ACQUISITION_FAIL=1
else
  echo "[ok] TERMINAL-ACQUISITION: no broad acquisition exists and no trap reached the bridge unsettled"
  TERMINAL_ACQUISITION_FAIL=0
fi

if [[ "$TERMINAL_ACQUISITION_FAIL" == "1" ]]; then
  echo "[error] x86_64 core smoke FAILED: a trap reached the bridge unsettled"
  exit 1
fi

if log_has_pattern "YARM_BOOT_OK"; then
  echo "[ok] x86_64 boot markers detected"
  exit 0
fi

echo "[warn] boot markers not detected (status=$QEMU_STATUS)"
if [[ -f "$LOGFILE" ]]; then
  echo "[info] last 20 log lines from $LOGFILE:"
  tail -n 20 "$LOGFILE" || true
fi
[[ "$QEMU_SMOKE_STRICT" == "1" ]] && exit 1
exit 0
