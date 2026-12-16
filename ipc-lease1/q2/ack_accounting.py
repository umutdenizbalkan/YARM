"""Per boot: production ack counters (reserve = commit + cancel), fuses, census, anomaly classes."""
import gzip, re, sys
for path in sys.argv[1:]:
    op = gzip.open if path.endswith(".gz") else open
    q, f, c, an = {}, {}, {}, {}
    with op(path, "rt", errors="replace") as fh:
        for line in fh:
            if line.startswith(("IPC_DIRECT_PRODUCTION_ACK_QUIESCENT ", "IPC_DIRECT_PRODUCTION_ACK_FUSES ", "IPC_DIRECT_WAITER_CENSUS ")):
                kv = dict(re.findall(r"(\w+)=(\S+)", line))
                tgt = q if line.startswith("IPC_DIRECT_PRODUCTION_ACK_Q") else f if "FUSES" in line else c
                tgt[kv["dir"]] = kv
            elif line.startswith("IPC_DIRECT_ACK_RELEASE_ANOMALY "):
                kv = dict(re.findall(r"(\w+)=(\S+)", line))
                k = f"{kv['store']}:{kv['class']}"; an[k] = an.get(k, 0) + 1
    for d in ("nr6", "nr7"):
        a, b, e = q.get(d, {}), f.get(d, {}), c.get(d, {})
        try:
            bal = int(a["reserve"]) - int(a["commit"]) - int(a["cancel"])
        except KeyError:
            bal = "?"
        print(f"{path} {d} reserve={a.get('reserve')} commit={a.get('commit')} cancel={a.get('cancel')} "
              f"reserve-commit-cancel={bal} live={a.get('live')} endpoint_live={b.get('endpoint_live')} "
              f"not_committed={b.get('not_committed')} duplicate_release={b.get('duplicate_release')} "
              f"duplicate_consume={b.get('duplicate_consume')} spent_probes={b.get('spent_probes')} "
              f"waiters={e.get('waiters_current')} live_leases={e.get('live_leases')} receive_mismatch={e.get('receive_mismatch')}")
    print(f"{path} anomalies={an or '-'}")
