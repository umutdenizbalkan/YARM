import re, sys, subprocess, gzip, collections
# For each raced queued call the D2 checker binds to a record, how was it answered?
def load(p):
    op = gzip.open if p.endswith('.gz') else open
    with op(p, 'rt', errors='replace') as f: return f.read().replace('\r', '')
for p in sys.argv[2:]:
    txt = load(p); tmp = sys.argv[1] + '/cur.log'; open(tmp, 'w').write(txt)
    out = subprocess.run(['python3', '-I', 'scripts/check-d2-publish-race.py', tmp], capture_output=True, text=True).stdout
    recs = re.findall(r"race line=\d+ tid=\d+ route=split wait_gen=\d+ record=\('(\d+)', '(\d+)'\)", out)
    verdict = [l for l in out.splitlines() if 'verdict' in l.lower() or l.startswith('D2')][:2]
    c = collections.Counter()
    for i, g in recs:
        k1 = f"record_index={i} record_generation={g} "
        direct = len(re.findall(r"(?m)^IPCREPLY_DIRECT_TERMINAL_CLAIM[^\n]*" + re.escape(k1) + r"[^\n]*resolution=commit", txt)) + \
                 len(re.findall(r"(?m)^IPC_REPLY_DIRECT_CAP_SETTLED[^\n]*" + re.escape(k1) + r"[^\n]*terminal_committed=1", txt))
        queued = len(re.findall(r"(?m)^IPC_REPLY_QUEUED_SPLIT_OK " + re.escape(k1), txt))
        c[(direct, queued)] += 1
    allq = len(re.findall(r"(?m)^IPC_REPLY_QUEUED_SPLIT_OK ", txt))
    print(p.split('/')[-2] if p.endswith('norm.log') or p.endswith('boot.log') else p.split('/')[-1],
          'raced_records=', len(recs), 'by(direct,queued)=', dict(c), 'all_queued_replies=', allq, '|', ' / '.join(verdict)[:160])
