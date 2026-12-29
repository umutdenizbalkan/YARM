"""usage: cost.py QROOT_OUT : measured time of each live delivery, and how often routes and stages occur. From raw logs."""
import re, sys, os, gzip
for a in ("x86_64", "aarch64", "riscv64"):
    p = f"{sys.argv[1]}/{a}/vm-copyout3/boot.log"
    b = (open(p, errors="replace") if os.path.exists(p) else gzip.open(p + ".gz", "rt", errors="replace")).read().replace("\r", "")
    t = re.findall(r"^VS2_PARK_PAGES tid=\d+ wait_gen=\d+ begin_ns=(\d+) end_ns=(\d+) before=(\d/\d)", b, re.M)
    us = [(w == "0/1", (int(e) - int(s)) // 1000) for s, e, w in t]
    print(a, "store_us writable", [u for c, u in us if not c], "two_cow_pages", [u for c, u in us if c])
    w = b[b.index("VS2_PARK_BEGIN"):b.index("VS2_PARK_END")]
    print(a, "deliveries by class", {k: len(re.findall(rf"^DISPATCH_POST_WORK_DONE kind={k} ", w, re.M)) for k in ("blocked_waiter_plain", "blocked_waiter_ordinary_cap", "blocked_waiter_reply_cap")},
          "private", w.count("VS2_PARK_COPY "), "refused", w.count("PARKED_DELIVERY_REFUSED"))
