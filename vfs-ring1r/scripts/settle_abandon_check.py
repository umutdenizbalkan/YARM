#!/usr/bin/env python3
"""VFS-RING1 recovery qualification — the predeclared check of a settlement-witness boot (T)
against its refusal control (N) of the same port and image placement.

The witness image's directed placement (every participant rotated over both CPUs) changes the
abandon witness's timing on x86_64: in dev boots dev7 and dev9 (witness) and dev11 (control, the
pre-repair refusal policy) abandon round 1 came out identically wrong (round 0's abandoned reply
slots reclaimed only during round 1), with no NR 6 settlement anywhere in the abandon rounds.

Verdict (exit status):
  0 result=clean       T's grade has no failure.
  0 result=attributed  every T failure is an abandon-witness failure (SEAL naming only
                       abandon_* checks, or F16 on an abandon round), SETTLE is not among them,
                       no IPCCALL_QUEUED_SPLIT_SETTLED lies between VS1_ABANDON_BEGIN and the
                       exit round, and N logged the same client outcome (mode, sent, timed_out, busy, other, acked,
                       released) for every abandon round.
  1 result=fail        anything else (named on the line).

Usage: settle_abandon_check.py T_DIR N_DIR
"""
import gzip
import os
import re
import sys

# The clients' outcome per round. VFS's own counters (vfs_nr7, vfs_backend_calls) are not
# compared: they vary between runs of one image (dev7 and dev9, round 2).
OUTCOME = ("mode", "sent", "timed_out", "busy", "other", "acked", "released")


def lines_of(d, name):
    for p in (os.path.join(d, name), os.path.join(d, name + ".gz")):
        if os.path.exists(p):
            op = gzip.open if p.endswith(".gz") else open
            with op(p, "rt", errors="replace") as fh:
                return [x.rstrip("\r\n") for x in fh]
    return None


def kv(s):
    return dict(m.groups() for m in re.finditer(r"(\w+)=(\S+)", s))


def rounds(log):
    out = {}
    for x in log:
        if "msg=VS1_ABANDON round=" in x:
            f = kv(x[x.index("msg=VS1_ABANDON ") + 16:])
            out[f["round"]] = tuple(f.get(k) for k in OUTCOME)
    return out


def main(t_dir, n_dir):
    grade = lines_of(t_dir, "grade-perf.txt")
    t_log = lines_of(t_dir, "boot.log")
    n_log = lines_of(n_dir, "boot.log")
    if grade is None or t_log is None:
        return "fail", "the witness boot has no grade or log"
    fails = [x for x in grade if x.startswith("[fail] ")]
    if not fails and any("result=ok" in x for x in grade if x.startswith("VFS_PERF_GRADE")):
        return "clean", "no failure"
    bad = []
    for x in fails:
        rule, why = x[7:].split(":", 1)
        why = why.strip()
        if rule == "SEAL":
            named = re.findall(r"'([a-z_0-9]+)'", why[why.find("failed checks"):])
            if not named or not all(c.startswith("abandon") for c in named):
                bad.append(x)
        elif rule == "F16":
            if not re.match(r"abandon(\d+|_exit\d*|_before\d*)\b", why):
                bad.append(x)
        else:
            bad.append(x)
    if bad:
        return "fail", f"{len(bad)} failure(s) outside the abandon witness, first: {bad[0][:160]}"
    begin = next((i for i, x in enumerate(t_log) if "msg=VS1_ABANDON_BEGIN " in x), None)
    end = next((i for i, x in enumerate(t_log) if "msg=VS1_ABANDON round=exit " in x), None)
    if begin is None or end is None:
        return "fail", "the witness boot has no complete abandon witness"
    settled = [x for x in t_log[begin:end] if "IPCCALL_QUEUED_SPLIT_SETTLED " in x]
    if settled:
        return "fail", f"{len(settled)} NR 6 settlement(s) inside the abandon rounds"
    if n_log is None:
        return "fail", "the control boot has no log"
    t_r, n_r = rounds(t_log), rounds(n_log)
    if not t_r or t_r != n_r:
        diff = sorted(k for k in set(t_r) | set(n_r) if t_r.get(k) != n_r.get(k))
        return "fail", f"the control's abandon rounds differ from the witness's: rounds {diff}"
    return "attributed", (f"{len(fails)} abandon-witness failure(s); no settlement in the abandon "
                          f"rounds; the control logged the same outcome for rounds {sorted(t_r)}")


if __name__ == "__main__":
    verdict, why = main(sys.argv[1], sys.argv[2])
    print(f"SETTLE_ABANDON_CHECK result={verdict} {why}")
    sys.exit(0 if verdict in ("clean", "attributed") else 1)
