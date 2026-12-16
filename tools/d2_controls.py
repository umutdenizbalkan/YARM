#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""IPC-SEAL1 §6 — S6 terminal-commit controls against the UNMODIFIED D2 checker.

Loads `scripts/check-d2-publish-race.py` from the candidate tree (read-only; nothing is written
there) and runs its `check_lines` over each real fixture in `scripts/fixtures/d2-publish-race/`
after one predeclared mutation of the S6 evidence for the raced record.  For every control the
harness prints the checker's verdict and the verdict the S6 contract text requires
(check-d2-publish-race.py:56-64 and the producer at syscall_split.rs:9532-9568):

* `settled=` is the result of `commit_reply_terminal_locked` / `release_reply_terminal_locked`
  (terminal_ownership.rs:520 `Reserved(owner) -> Completed(owner)` CAS). `settled=0` with
  `resolution=commit` means the commit was REFUSED: no terminal was committed.
* `result=ok` on that line is a constant and proves nothing.

A control whose observed verdict differs from the contract verdict is a checker GAP. The harness
never edits the checker; it reports.

usage: d2_controls.py <candidate-tree> [out.tsv]
"""
import importlib.util
import os
import sys


def load(tree):
    p = os.path.join(tree, "scripts", "check-d2-publish-race.py")
    spec = importlib.util.spec_from_file_location("d2chk", p)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def main():
    tree = sys.argv[1]
    out = sys.argv[2] if len(sys.argv) > 2 else None
    chk = load(tree)
    fx_dir = os.path.join(tree, "scripts", "fixtures", "d2-publish-race")
    rows = [("fixture", "control", "observed", "observed_rules", "contract", "gap")]
    for name in sorted(os.listdir(fx_dir)):
        base = [l for l in chk.norm(open(os.path.join(fx_dir, name)).read()) if not l.startswith("#")]
        rep = chk.check_lines(base)
        if rep.verdict() != "ok" or not rep.events:
            rows.append((name, "C0_baseline", rep.verdict(), "", "ok", "BASELINE_NOT_OK"))
            continue
        race = next(i for i, x in enumerate(base) if x.startswith("D2_PUBLISH_RACE_UNWIND"))
        enq = next(i for i in range(race, -1, -1) if base[i].startswith("IPCCALL_QUEUED_SPLIT_OK"))
        rec = (chk.kv(base[enq])["record_index"], chk.kv(base[enq])["record_generation"])
        tag = f"record_index={rec[0]} record_generation={rec[1]} "
        cm = next(i for i, x in enumerate(base) if chk.is_commit(x) and tag in x)
        line = base[cm]
        plain = line.startswith("IPCREPLY_DIRECT_TERMINAL_CLAIM")

        def sub(a, b):
            assert a in line, (name, a, line)
            return base[:cm] + [line.replace(a, b)] + base[cm + 1:]

        ctl = [("C0_committed_settled", base, "ok")]
        if plain:
            ctl += [
                ("C1_commit_unsettled(settled=1->0)", sub("settled=1", "settled=0"), "defect"),
                ("C2_settled_missing", sub(" settled=1", ""), "defect_or_unverified"),
                ("C3_settled_malformed(settled=x)", sub("settled=1", "settled=x"), "defect_or_unverified"),
                ("C4_release_instead_of_commit", sub("resolution=commit settled=1", "resolution=release settled=1"),
                 "unverified"),
                ("C5_duplicate_commit", base[:cm + 1] + [line] + base[cm + 1:], "defect"),
                ("C6_wrong_record_generation", sub(f"record_generation={rec[1]} ",
                                                   f"record_generation={int(rec[1]) + 1} "), "defect"),
                ("C7_plain_and_cap_same_terminal", base[:cm + 1] + [
                    f"IPC_REPLY_DIRECT_CAP_SETTLED record_index={rec[0]} record_generation={rec[1]} replier_tid=1 "
                    "caller_tid=2 consumed=1 replier_revoked=1 caller_revoked=1 terminal_committed=1 result=ok"]
                 + base[cm + 1:], "defect"),
                ("C8_commit_unsettled_result_fail", sub("settled=1 result=ok", "settled=0 result=fail"), "defect"),
                ("C9_unsettled_commit_plus_settled_commit", base[:cm] + [line.replace("settled=1", "settled=0")]
                 + base[cm:], "ok"),
            ]
        else:
            ctl += [
                ("C1c_cap_unsettled(terminal_committed=1->0)",
                 sub("terminal_committed=1", "terminal_committed=0"), "defect"),
                ("C2c_cap_field_missing", sub(" terminal_committed=1", ""), "defect_or_unverified"),
                ("C5c_duplicate_cap_settle", base[:cm + 1] + [line] + base[cm + 1:], "defect"),
                ("C6c_wrong_record_generation", sub(f"record_generation={rec[1]} ",
                                                    f"record_generation={int(rec[1]) + 1} "), "defect"),
                ("C7c_plain_and_cap_same_terminal", base[:cm + 1] + [
                    f"IPCREPLY_DIRECT_TERMINAL_CLAIM record_index={rec[0]} record_generation={rec[1]} replier_tid=1 "
                    "terminal=Reply resolution=commit settled=1 result=ok"] + base[cm + 1:], "defect"),
            ]
        for cname, lines, want in ctl:
            r = chk.check_lines(lines)
            got = r.verdict()
            rules = sorted({m.split(":")[0] for m in (r.defects + r.unverified)})
            ok = got == want or (want == "defect_or_unverified" and got in ("defect", "unverified"))
            rows.append((name, cname, got, ",".join(rules), want, "" if ok else "GAP"))
    text = "\n".join("\t".join(r) for r in rows) + "\n"
    sys.stdout.write(text)
    if out:
        open(out, "w").write(text)
    gaps = sum(1 for r in rows[1:] if r[5])
    print(f"D2_S6_CONTROLS controls={len(rows) - 1} gaps={gaps}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
