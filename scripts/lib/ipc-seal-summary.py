#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""IPC-SEAL2 (IPC-SF10) — the direct-IPC seal's one-line verdict, `IPC_DIRECT_SEAL_SUMMARY`.

The kernel prints it once, in every console mode, after its verbose evidence. It is the only seal
evidence a `console-quiet` boot carries. `check(lines, windows, require)` returns
(state, fields, problems): `state` is the kernel's own result, or

  unobserved  no summary in the boot. A problem only with `require`; a boot from before the summary
              is unobserved, never clean;
  invalid     the record cannot be used: more than one, truncated (it must close with `end=1`),
              malformed, or contradicting itself or the verbose seal printed beside it.

Every state but `ok` is a problem (`unobserved` only with `require`), and so is a summary printed
inside one of `windows`, the (first, last) line indexes of the timed phases.

  python3 -I scripts/lib/ipc-seal-summary.py [--quiet] LOG   # exit 0 only for a clean seal
  python3 -I scripts/lib/ipc-seal-summary.py --self-test
"""
import re
import sys

TAG = "IPC_DIRECT_SEAL_SUMMARY"
VERBOSE = "IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL nr6_ok="
RECORD = re.compile(
    r"IPC_DIRECT_SEAL_SUMMARY v=1 result=(?P<result>ok|fail|inconclusive|unobserved|skipped) "
    r"why=(?P<why>[0-9a-f]{3}) prod=(?P<prod>[01]) cpus=(?P<cpus>[1-9]\d{0,2}) "
    r"samples=(?P<samples>[1-9]|10) nr6=(?P<nr6>[0-7][0-9a-f]{2}) nr7=(?P<nr7>[0-7][0-9a-f]{2}) "
    r"census=(?P<census>[01]{2}|--) fatal=(?P<fatal6>\d{1,9})/(?P<fatal7>\d{1,9}) "
    r"benign=(?P<benign6>\d{1,9})/(?P<benign7>\d{1,9}) live=(?P<live6>\d{1,9})/(?P<live7>\d{1,9}) end=1")
ALL = "7ff"
# `why` bits (src/kernel/direct_ipc_seal.rs, mod why).
FAILURES, OPEN, NO_CENSUS, DISABLED, LEAK = 0x03F, 0x0C0, 0x100, 0x200, 0x020
# The result the reasons require, in the kernel's order of precedence.


def expected(why, prod):
    if not prod:
        return {DISABLED: "skipped", DISABLED | LEAK: "fail"}.get(why)
    if why & (DISABLED | LEAK):
        return None
    if why & FAILURES:
        return "fail"
    if why & NO_CENSUS:
        return "unobserved"
    return "inconclusive" if why & OPEN else "ok"


def contradictions(f):
    out = []
    want = expected(int(f["why"], 16), f["prod"] == "1")
    if f["result"] != want:
        out.append(f"result={f['result']} but why={f['why']} prod={f['prod']} means {want}")
    if (f["census"] == "--") != bool(int(f["why"], 16) & NO_CENSUS) and f["prod"] == "1":
        out.append(f"census={f['census']} but why={f['why']}")
    if f["prod"] == "1" and (int(f["fatal6"]) or int(f["fatal7"])) and f["result"] != "fail":
        out.append(f"fatal={f['fatal6']}/{f['fatal7']} but result={f['result']}")
    if f["result"] == "ok" and not (f["nr6"] == f["nr7"] == ALL and f["census"] == "11"):
        out.append(f"result=ok with nr6={f['nr6']} nr7={f['nr7']} census={f['census']}")
    return out


def check(lines, windows=(), require=False):
    found = [(i, l.rstrip("\r\n")) for i, l in enumerate(lines) if TAG in l]
    if not found:
        return "unobserved", None, ["no summary in the boot"] if require else []
    if len(found) > 1:
        return "invalid", None, [f"{len(found)} summaries (lines {[i + 1 for i, _ in found]})"]
    i, line = found[0]
    text = line[line.index(TAG):]
    m = RECORD.fullmatch(text)
    if not m:
        how = "malformed" if text.endswith(" end=1") else "truncated"
        return "invalid", None, [f"line {i + 1}: {how}: {text!r}"]
    f = m.groupdict()
    bad = contradictions(f)
    verbose = [l[l.index(VERBOSE):].split() for l in lines if VERBOSE in l]
    if verbose:
        said = f"nr6_ok={int(f['nr6'] == ALL)} nr7_ok={int(f['nr7'] == ALL)} " \
               f"census_ok={int(f['census'] == '11')} result={f['result']}"
        if len(verbose) > 1 or " ".join(verbose[0][1:]) != said:
            bad.append(f"the verbose seal says {[' '.join(v[1:]) for v in verbose]}, the summary {said}")
    if bad:
        return "invalid", f, bad
    problems = []
    if any(lo <= i <= hi for lo, hi in windows):
        problems.append(f"line {i + 1}: printed inside a timed phase")
    if f["result"] != "ok":
        problems.append(f"the kernel's verdict is {f['result']} (why={f['why']} nr6={f['nr6']} "
                        f"nr7={f['nr7']} census={f['census']} fatal={f['fatal6']}/{f['fatal7']})")
    return f["result"], f, problems


GOOD = ("IPC_DIRECT_SEAL_SUMMARY v=1 result=ok why=000 prod=1 cpus=2 samples=1 nr6=7ff nr7=7ff "
        "census=11 fatal=0/0 benign=3/9 live=6/6 end=1")


def self_test():
    n = 0

    def expect(state, clean, lines, why, **kw):
        nonlocal n
        n += 1
        got, _, problems = check(lines, **kw)
        if got != state or clean != (not problems):
            raise AssertionError(f"{why}: got {got} {problems}")

    def edit(old, new, src=GOOD):
        assert old in src, old
        return src.replace(old, new, 1)

    expect("ok", True, ["noise", GOOD, "noise"], "a clean seal", require=True)
    expect("ok", True, ["[info] " + GOOD + "\r\n"], "a prefixed record", require=True)
    expect("unobserved", True, ["KCONSOLE_MODE mode=quiet"], "an old quiet log, not required")
    expect("unobserved", False, ["KCONSOLE_MODE mode=quiet"], "a missing record", require=True)
    expect("invalid", False, [GOOD, GOOD], "a duplicate")
    expect("invalid", False, [GOOD, edit("ok why=000", "fail why=001")], "two different records")
    for cut in range(len("IPC_DIRECT_SEAL_SUMMARY"), len(GOOD)):
        expect("invalid", False, [GOOD[:cut]], f"cut at byte {cut}")
    for old, new in (("v=1", "v=2"), ("result=ok", "result=OK"), ("why=000 ", ""), ("nr7=7ff", "nr7=fff"),
                     ("nr6=7ff nr7=7ff", "nr7=7ff nr6=7ff"), ("samples=1", "samples=11"),
                     ("live=6/6", "live=6"), ("end=1", "end=1 end=1"), ("end=1", "end=1USER_LOG tid=1"),
                     ("fatal=0/0", "fatal=-1/0")):
        expect("invalid", False, [edit(old, new)], f"malformed: {new!r}")
    for old, new in (("why=000", "why=001"), ("nr6=7ff", "nr6=5ff"), ("census=11", "census=10"),
                     ("census=11", "census=--"), ("fatal=0/0", "fatal=0/1"), ("prod=1", "prod=0"),
                     ("result=ok", "result=fail"), ("result=ok", "result=inconclusive"),
                     ("result=ok why=000", "result=ok why=080"),
                     ("result=ok why=000", "result=inconclusive why=081"),
                     ("result=ok why=000", "result=skipped why=200")):
        expect("invalid", False, [edit(old, new)], f"contradictory: {new!r}")
    fail = edit("result=ok why=000", "result=fail why=001")
    for state, line in (("fail", edit("fatal=0/0", "fatal=1/0", fail)),
                        ("inconclusive", edit("result=ok why=000", "result=inconclusive why=080")),
                        ("unobserved", edit("census=11", "census=--", edit(
                            "result=ok why=000", "result=unobserved why=100"))),
                        ("skipped", edit("prod=1", "prod=0", edit(
                            "result=ok why=000", "result=skipped why=200")))):
        expect(state, False, [line], f"an honest {state} is not a pass")
    seal = "IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL nr6_ok=1 nr7_ok=1 census_ok=1 result=ok"
    expect("ok", True, [seal, GOOD], "the verbose seal agrees", require=True)
    expect("invalid", False, [edit("nr7_ok=1", "nr7_ok=0", seal), GOOD], "the verbose seal disagrees")
    expect("invalid", False, [seal, seal, GOOD], "two verbose seals")
    expect("ok", True, ["a", "b", "c", GOOD], "after the phases", windows=[(0, 1), (1, 2)])
    expect("ok", False, ["a", GOOD, "c"], "inside a phase", windows=[(0, 2)])
    print(f"ipc-seal-summary self-test ok ({n} cases)")


def main(argv):
    if argv == ["--self-test"]:
        self_test()
        return 0
    logs = [a for a in argv if a != "--quiet"]
    if len(logs) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    with open(logs[0], "r", errors="replace") as fh:
        lines = fh.read().replace("\r", "\n").split("\n")
    state, fields, problems = check(lines, require=True)
    # --quiet: the boot must also prove that its console was the quiet one.
    if "--quiet" in argv and (sum("KCONSOLE_MODE mode=quiet" in l for l in lines) != 1
                              or any(VERBOSE in l for l in lines)):
        problems.append("not a quiet boot")
    for p in problems:
        print(f"[fail] IPC_SEAL: {p}")
    print(f"IPC_SEAL_SUMMARY_GRADE state={state} fields={fields} result={'fail' if problems else 'ok'}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
