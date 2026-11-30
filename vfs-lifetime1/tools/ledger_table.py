#!/usr/bin/env python3
"""VFS-LIFETIME1 — tabulate the kernel grant ledger of one boot (baseline or repaired).

For every NR 29 use (VL1_GRANT_USE) print the image, the grant's capability count at the use, and
the ledger right after it: live slice objects, their capability references, and the grant slots
held by initramfs (the NR 28 caller), VFS (the task that relays: the CNode, other than initramfs
and PM, whose slice count rises with each grant) and PM (pid 3). With --checkpoints, also print
init's checkpoint ledgers (repaired builds). Usage: ledger_table.py BOOT_LOG [--checkpoints]"""
import re
import sys

KV = re.compile(r"(\w+)=(\S+)")


def main():
    path = sys.argv[1]
    cps = "--checkpoints" in sys.argv
    lines = open(path, encoding="utf-8", errors="replace").read().replace("\r", "\n").split("\n")
    ledgers = []
    cur = None
    initramfs = None
    for i, l in enumerate(lines):
        m = re.search(r"CREATE_INITRAMFS_FILE_SLICE_MO_OK tid=(\d+)", l)
        if m and initramfs is None:
            initramfs = m.group(1)
        if "VL1_LEDGER event=" in l:
            cur = [i, dict(KV.findall(l[l.index("VL1_LEDGER "):])), {}]
            ledgers.append(cur)
        elif "VL1_LEDGER_CNODE " in l and cur:
            f = dict(KV.findall(l[l.index("VL1_LEDGER_CNODE "):]))
            cur[2][f["pid"]] = (int(f["occupied"]), int(f["slice"]))
    print(f"# {path}\n# initramfs={initramfs} pm=3 vfs=10002")
    print("| # | image | cap_refcount at use | live slice objects | slice cap refs | initramfs slots | VFS slots | PM slots | links |")
    print("|---|---|---|---|---|---|---|---|---|")
    n = 0
    for i, l in enumerate(lines):
        if "VL1_GRANT_USE " not in l:
            continue
        u = dict(KV.findall(l[l.index("VL1_GRANT_USE "):]))
        after = next((x for x in ledgers if x[0] > i and x[1].get("event") == "nr29_use"), None)
        if not after:
            continue
        n += 1
        f, cn = after[1], after[2]
        g = lambda p: cn.get(p, (0, 0))[1]
        print(f"| {n} | {u['image_id']} | {u['cap_refcount']} | {f['live_slice_mo']} | {f['slice_cap_refs']} | "
              f"{g(initramfs)} | {g('10002')} | {g('3')} | {f['links']} |")
    if cps:
        print("\n| checkpoint | live slice objects | slice cap refs | slice slots | initramfs occ/slice | VFS occ/slice | PM occ/slice | links |")
        print("|---|---|---|---|---|---|---|---|")
        for i, l in enumerate(lines):
            m = re.search(r"msg=VL1_CHECKPOINT tag=(\S+)", l)
            if not m:
                continue
            led = next((x for x in reversed(ledgers) if x[0] < i and x[1].get("event") == "nr22_refused"), None)
            if not led:
                continue
            f, cn = led[1], led[2]
            o = lambda p: "%d/%d" % cn.get(p, (0, 0))
            print(f"| {m.group(1)} | {f['live_slice_mo']} | {f['slice_cap_refs']} | {f['slice_slots']} | "
                  f"{o(initramfs)} | {o('10002')} | {o('3')} | {f['links']} |")


if __name__ == "__main__":
    main()
