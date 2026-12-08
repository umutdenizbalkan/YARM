#!/usr/bin/env python3
"""VFS-RING1 qual-1z: the home CPU of VFS's lane 1 (the thread serving the /ram mount, the lane every
SESSION1 benchmark request crosses). The kernel fixes a task's home at its first enqueue; this reads
it as the CPU of the lane thread's first dispatch after its SPAWN_THREAD_SPLIT_OK.

Usage: lane_home.py BOOT_LOG[.gz]   (a RISC-V verbose boot log)
Prints: lane1_tid=T home_cpu=N first_dispatch_line=L recv_cpu0=a recv_cpu1=b
(recv: IPC_RECV_BLOCK_SPLIT_DONE lines of T per CPU over the log read; with --head N only the
first N lines are read)."""
import gzip
import re
import sys

args = sys.argv[1:]
head = None
if "--head" in args:
    i = args.index("--head")
    head = int(args[i + 1])
    del args[i:i + 2]
path = args[0]
op = gzip.open if path.endswith(".gz") else open


def lines():
    with op(path, "rt", errors="replace") as fh:
        for n, line in enumerate(fh, 1):
            if head and n > head:
                return
            yield n, line.rstrip("\r\n")


tid = None
for n, line in lines():
    m = re.search(r"VFS_LANE_START lane=1 tid=(\d+)", line)
    if m:
        tid = m.group(1)
        break
    if n > 200000:
        break
if tid is None:
    print("lane1_tid=None home_cpu=None first_dispatch_line=None recv_cpu0=0 recv_cpu1=0")
    sys.exit(1)
spawned = False
home = first = None
recv = {"0": 0, "1": 0}
disp = re.compile(r"(?:DEQUEUE_OK cpu=([01]) (?:tid|incoming)=" + tid + r"\b)|(?:DISPATCH_DONE result=switch cpu=([01]) incoming=" + tid + r"\b)")
rcv = re.compile(r"IPC_RECV_BLOCK_SPLIT_DONE cpu=([01]) tid=" + tid + r"\b")
for n, line in lines():
    if not spawned:
        spawned = re.search(r"SPAWN_THREAD_SPLIT_OK parent_tid=\d+ tid=" + tid + r"\b", line) is not None
        continue
    if home is None:
        m = disp.search(line)
        if m:
            home, first = m.group(1) or m.group(2), n
    m = rcv.search(line)
    if m:
        recv[m.group(1)] += 1
print(f"lane1_tid={tid} home_cpu={home} first_dispatch_line={first} recv_cpu0={recv['0']} recv_cpu1={recv['1']}")
