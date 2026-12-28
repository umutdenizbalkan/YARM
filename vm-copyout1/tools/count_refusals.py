import gzip,re,sys
for p in sys.argv[1:]:
    t=gzip.open(p,'rt',errors='replace').read().replace('\r','').split('\n')
    a=[i for i,l in enumerate(t) if re.search(r'VS2_CASE case=L5',l)]; b=[i for i,l in enumerate(t) if re.search(r'VS2_CASE case=L6',l)]
    d=[l for l in t[a[0]:b[0]] if l.startswith('YARM_LOCK_SPLIT_DISPATCH') and ' nr=18 ' in l]
    bad=[l for l in d if 'handled_err' in l]
    allbad=[l for l in t if l.startswith('YARM_LOCK_SPLIT_DISPATCH') and ' nr=18 ' in l and 'handled_err' in l]
    print(p,'L5..L6 lines',a,b,'nr18 dispatches',len(d),'refused',len(bad),'in the boot',len(allbad)); 
    for l in bad: print('   ',l)
