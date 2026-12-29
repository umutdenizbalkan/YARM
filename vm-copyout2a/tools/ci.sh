#!/bin/bash
# ci.sh OUT RUN... : keep a run's record, its jobs and the test counts of its logs
O=$1; shift; mkdir -p $O; R=repos/umutdenizbalkan/yarm/actions
for r in "$@"; do gh api $R/runs/$r --jq '{id,name,event,head_branch,head_sha,status,conclusion,created_at,updated_at,html_url}' >$O/$r.json
 gh api "$R/runs/$r/jobs?per_page=100" --jq '.jobs[]|[.id,.name,.conclusion]|@tsv' >$O/$r-jobs.txt
 for j in $(cut -f1 $O/$r-jobs.txt); do gh api $R/jobs/$j/logs 2>/dev/null | grep -a 'VERIFIED_TESTS' | sed "s/^[^ ]* /$j /"; done >$O/$r-tests.txt; [ -s $O/$r-tests.txt ] || rm $O/$r-tests.txt
 echo "$r $(python3 -I -c "import json,sys;d=json.load(open(sys.argv[1]));print(d['name'],d['head_sha'][:8],d['conclusion'])" $O/$r.json) jobs=$(wc -l <$O/$r-jobs.txt) success=$(grep -c 'success$' $O/$r-jobs.txt)"; done
