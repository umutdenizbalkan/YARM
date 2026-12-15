#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""VFS-FORK1 Q2 verdicts, evaluated from a run directory exactly as predeclared
(predeclared-q2-2026-12-15.txt; from Q4 with the one amendment of predeclared-q4-2026-12-15.txt:
HC2_fs also expects FS_TWIN, whose lease assertion candidate 1349a3d added).
Usage: vf1_verdict.py RUN_DIR [STEP ...]. Prints one line per step: `<step> PASS|FAIL|MISSING <why>` and a final `VF1_Q2 result=pass|fail`."""
import os
import re
import sys

D = sys.argv[1]
ONLY = set(sys.argv[2:])

FS_B = "fork_b_parent_write_after_fork_is_refused_before_the_backend"
FS_C = "fork_c_parent_read_after_fork_is_refused_and_keeps_the_sentinel"
FS_D = "fork_d_a_child_using_inherited_registrations_never_reaches_the_backend"
FS_F = "fork_f_an_existing_ring_refuses_and_its_registrations_still_clean_up"
FS_G = "fork_g_a_new_ring_on_a_pre_fork_control_window_is_refused"
FS_H = "fork_h_pre_fork_data_windows_and_leases_are_refused_on_a_fresh_ring"
FS_TWIN = "e2e_after_fork_the_queue_refuses_everything"
RT_J = "fork_j_a_failed_fork_and_repeated_forks_each_stale_everything_older"
RT_K = "fork_k_a_fork_racing_a_sibling_threads_io"
CP_INHERITED = {
    "sup_l5b_crash_test_binary_and_staging_are_test_gated",
    "sup_l6b_runtime_handoff_markers_and_guardrails_are_wired",
}
SF, PF, RF = "393216", "393217", "327684"
LIFE_OK = f"case=forkwin st=0 forked=1 pre=1 w={SF} file=0 r={SF} dest=1 cw={SF} cursor=1"
FW_OK = (f"ring={RF} pool={PF} lease={RF} fresh=1 fresh_ring=1 cleanup=127 d_created=1 "
         "d_accepted=1 d_refused_owner=0")
LIFE_NC1 = "case=forkwin st=0 forked=1 pre=1 w=0 file=1 r=0 dest=1 cw=0 cursor=2"
FW_NC1 = (f"ring={RF} pool={PF} lease={RF} fresh=1 fresh_ring=1 cleanup=127 d_created=1 "
          "d_accepted=1 d_refused_owner=2")


def read(p):
    try:
        with open(os.path.join(D, p), errors="replace") as f:
            return f.read()
    except OSError:
        return None


def rc_of(step):
    s = read("summary.txt") or ""
    m = re.findall(rf"^{re.escape(step)} rc=(\d+)", s, re.M)
    return int(m[-1]) if m else None


def failed_names(log):
    return {m.split("::")[-1] for m in re.findall(r"thread '([^']+)' \(\d+\) panicked", log)}


def result_line(log):
    m = re.findall(r"test result: (\w+)\. (\d+) passed; (\d+) failed", log)
    return m


def boot_line(logdir, tag):
    b = read(f"{logdir}/boot.log") or ""
    return [l.split(f"msg={tag} ", 1)[1].strip() for l in b.splitlines() if f"msg={tag} " in l]


verdicts = []


def v(step, ok, why):
    if ONLY and step not in ONLY:
        return
    if rc_of(step) is None and read(f"{step}.log") is None:
        verdicts.append((step, "MISSING", "not run"))
        return
    verdicts.append((step, "PASS" if ok else "FAIL", why))


def rc0(step, extra=None):
    log = read(f"{step}.log") or ""
    rc = rc_of(step)
    ok = rc == 0 and (extra is None or extra(log))
    v(step, ok, f"rc={rc}")


# Phase A
rc0("X_scope")
rc0("H1_fmt")
for g in ["G1_contract_gate", "G2_doc_enforcement_abi", "G3_proc_vfs_codec_freeze",
          "G4_service_arch_boundary", "G5_service_domain_ownership", "G6_kernel_arch_boundary",
          "G7_tid_allocation_policy", "G8_shell_syntax"]:
    rc0(g)
rc0("H2_hosted_lib", lambda l: all(r[0] == "ok" and r[2] == "0" for r in result_line(l)))
rc0("H2_kernel_fork_cow", lambda l: any(r[0] == "ok" and int(r[1]) > 0 for r in result_line(l)))
rc0("H3_integration", lambda l: all(r[2] == "0" for r in result_line(l)))
rc0("H4_user_rt_lib")
rc0("H4_user_rt_fork_epoch", lambda l: ("test result: ok. 2 passed" in l))
rc0("H4_user_rt_reply_settlement")
rc0("H4_user_rt_unwind")
rc0("H4_fs_servers_lib")
rc0("H4_fs_servers_perf")
rc0("H4_fs_servers_ring")
rc0("H4_fs_servers_fork_e2e", lambda l: ("test result: ok. 9 passed; 0 failed" in l))
rc0("H4_driver_servers_lib")
rc0("H4_driver_servers_witness")
cp = read("H4_crate_control_plane.log") or ""
v("H4_crate_control_plane",
  rc_of("H4_crate_control_plane") not in (0, None) and failed_names(cp) == CP_INHERITED,
  f"rc={rc_of('H4_crate_control_plane')} failed={sorted(failed_names(cp))}")
rc0("H4_check_control_plane_features")
rc0("H5_test_vfs_perf_scope")
rc0("H5_test_console_quiet_scope")
rc0("H6_ring_grader_self_test", lambda l: "grade-vfs-ring self-test: 54 cases ok" in l)
rc0("H6_perf_grader_self_test")
rc0("X3_cross_target", lambda l: l.count(" errors=0") == 9 and "errors=" in l
    and not re.search(r"errors=[1-9]", l))


def nc(step, want):
    log = read(f"{step}.log") or ""
    got = failed_names(log)
    rc = rc_of(step)
    if want:
        ok = rc not in (0, None) and got == want
    else:
        ok = rc == 0 and not got
    v(step, ok, f"rc={rc} failed={sorted(got)} want={sorted(want)}")


nc("HC1_fs_nc_fork_window", {FS_B, FS_C, FS_D})
nc("HC1_rt_nc_fork_window", {RT_J, RT_K})
nc("HC2_fs_nc_fork_data_window", {FS_TWIN, FS_F, FS_H})
nc("HC2_rt_nc_fork_data_window", {RT_J})
nc("HC3_fs_nc_fork_ctrl_window", {FS_G})
nc("HC3_rt_nc_fork_ctrl_window", set())

# Phase B (live)
for t in ["x86_64", "aarch64", "riscv64"]:
    st = f"R_quiet_strict_smp2_{t}"
    log = read(f"{st}.log") or ""
    g = read(f"R_quiet_{t}/grade-perf.txt") or ""
    life = boot_line(f"R_quiet_{t}", "VR1_LIFE")
    life = [l for l in life if l.startswith("case=forkwin")]
    fw = boot_line(f"R_quiet_{t}", "VF1_FORKWIN")
    child = boot_line(f"R_quiet_{t}", "VF1_FORKWIN_CHILD")
    ok = (rc_of(st) == 0
          and f"VFS_PERF_SMOKE arch={t} smp=2 profile=ring-quiet result=ok" in log
          and re.search(r"VFS_RING_GRADE .* result=ok failures=0 forkwin=1", g) is not None
          and life == [LIFE_OK] and fw == [FW_OK] and child == [f"write={SF} read={SF}"])
    v(st, ok, f"rc={rc_of(st)} life={life} fw={fw} child={child}")

st = "N_nc-fork-window_strict_smp2_aarch64"
log = read(f"{st}.log") or ""
g = read("N_nc-fork-window_aarch64/grade-perf.txt") or ""
rules = set(re.findall(r"^\[fail\] (\w+):", g, re.M))
life = [l for l in boot_line("N_nc-fork-window_aarch64", "VR1_LIFE") if l.startswith("case=forkwin")]
fw = boot_line("N_nc-fork-window_aarch64", "VF1_FORKWIN")
child = boot_line("N_nc-fork-window_aarch64", "VF1_FORKWIN_CHILD")
ok = (rc_of(st) == 0
      and "result=ok control_detected=1 rule=FORKWIN" in log
      and "FORKWIN" in rules and rules <= {"FORKWIN", "SEAL"}
      and life == [LIFE_NC1] and fw == [FW_NC1] and child == ["write=13 read=13"])
v(st, ok, f"rc={rc_of(st)} rules={sorted(rules)} life={life} fw={fw} child={child}")

st = "S_sync_quiet_strict_smp2_x86_64"
log = read(f"{st}.log") or ""
v(st, rc_of(st) == 0 and "VFS_PERF_SMOKE arch=x86_64 smp=2 profile=sync-quiet result=ok" in log,
  f"rc={rc_of(st)}")

fails = 0
for s, r, why in verdicts:
    print(f"{s} {r} {why}")
    fails += r != "PASS"
print(f"VF1_Q2 result={'pass' if fails == 0 else 'fail'} steps={len(verdicts)} not_pass={fails}")
sys.exit(1 if fails else 0)
