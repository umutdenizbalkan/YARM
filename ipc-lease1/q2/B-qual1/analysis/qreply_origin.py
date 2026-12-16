import re, sys, collections
for p in sys.argv[1:]:
    qcall = {}; qrep = []; tids = collections.Counter(); eps = collections.Counter()
    for l in open(p, errors='replace'):
        if l.startswith('IPCCALL_QUEUED_SPLIT_OK'):
            d = dict(re.findall(r'(\w+)=(\S+)', l)); qcall[(d['record_index'], d['record_generation'])] = d
        elif l.startswith('IPC_REPLY_QUEUED_SPLIT_OK'):
            d = dict(re.findall(r'(\w+)=(\S+)', l)); qrep.append(d)
    c = collections.Counter()
    for d in qrep:
        k = (d['record_index'], d['record_generation']); o = qcall.get(k)
        c['to_queued_call' if o else 'to_other_call'] += 1
        c['woken=' + d['woken']] += 1
        tids[(d['replier_tid'], o['tid'] if o else '?', d['endpoint'])] += 1
    print(p.split('/')[-3] + '/' + p.split('/')[-2], dict(c), 'qcalls=', len(qcall))
    print('   top (replier, caller, reply_ep):', tids.most_common(6))
