#!/usr/bin/env python3
"""VFS-RING1 recovery — the predeclared judgement of one pre-fix reproduction attempt (finding F3).

Reads one boot log (plain or .gz). A direct-route request is LOST when its reply record
(IPCCALL_DIRECT_SPLIT_OK ... record_index=R record_generation=G) is never named again in the log
(no reply, release or reclaim of R/G; the caller's own IPC_REPLY_TERMINAL_ARMED_SPLIT does
not count), and a COMPETING delivery into the same server is the plain
delivery IPC_RECV_DELIVER_TO_WAITER tid=<server> within the 40 lines before it.

Verdict line:  F3_REPRO result=recurred lost=N first_line=L   (a lost request with a competing
               delivery — the F3 signature)
               F3_REPRO result=not_recurred direct=N            (no such request)
Exit status 0 in both cases; 2 when the log is missing.
Usage: f3_lost_delivery_check.py BOOT_LOG
"""
import gzip
import re
import sys

path = sys.argv[1]
try:
    op = gzip.open if path.endswith(".gz") else open
    with op(path, "rt", errors="replace") as fh:
        lines = [x.rstrip("\r\n") for x in fh]
except OSError:
    print("F3_REPRO result=missing")
    sys.exit(2)
DIRECT = re.compile(r"IPCCALL_DIRECT_SPLIT_OK caller_tid=(\d+) server_tid=(\d+) .*record_index=(\d+) record_generation=(\d+)")
lost, direct = [], 0
for i, x in enumerate(lines):
    m = DIRECT.search(x)
    if not m:
        continue
    direct += 1
    server, idx, gen = m.group(2), m.group(3), m.group(4)
    keys = (f"record_index={idx} record_generation={gen}", f"reply_index={idx} generation={gen}",
            f"Reply {{ index: {idx}, generation: {gen} }}")
    # The caller's own wait arming names the record too; only a later reply, release or reclaim
    # answers it.
    named_later = any(any(k in y for k in keys) for y in lines[i + 1:]
                      if "IPC_REPLY_TERMINAL_ARMED_SPLIT" not in y)
    competing = any(f"IPC_RECV_DELIVER_TO_WAITER tid={server} " in y for y in lines[max(0, i - 40):i])
    if not named_later and competing:
        lost.append(i + 1)
if lost:
    print(f"F3_REPRO result=recurred lost={len(lost)} first_line={lost[0]} direct={direct}")
else:
    print(f"F3_REPRO result=not_recurred direct={direct}")
