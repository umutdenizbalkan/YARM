set -u; E=/home/user/wt-evidence/ipc-account1; C=31a00e4ee893b4ff1153b28a29411db10a9dcb19; Q=/home/user/q
until [ "$(grep -c LANE_DONE $Q/outB/STATUS)" = 2 ]; do sleep 1; done; echo "old lanes done $(date -u +%T)"
bash $E/q2/phaseA.sh /home/user/YARM $C c1b2c301870869b39ee3e29d2819fbbb6e7136b8 $Q/A $Q/outA3 >$Q/phaseA3.out 2>&1
python3 - <<'P' || { echo PHASE_A_FAIL; exit 1; }
import re,sys
o='/home/user/q/outA3/'; st=open(o+'STATUS').read(); rc=dict(re.findall(r'^(\S+) rc=(\d+)',st,re.M)); ok=True
exp1={'A9_crates','A0_base_bl5b4','A0_base_control_plane'}
for k,v in rc.items():
    if (v!='0')!=(k in exp1): print('BAD',k,v); ok=False
ok&=len(rc)>=22 and 'DONE' in st and st.count('porcelain=0')==len(rc)
l=open(o+'A1_lib.log').read(); f=re.findall(r'^FAILED (\S+)',l,re.M); print(re.findall('selected=.*',l),f)
ok&=len(f)==1 and f[0].endswith('the_cell_derives_and_fails_by_name_rather_than_exempting')
n=[(x.split()[0],int(re.search(r'selected=(\d+)',x)[1]),int(re.search(r'notok=(\d+)',x)[1])) for x in open(o+'A2_focused_counts.txt') if 'selected=' in x]
ok&=len(n)==17 and all(a>0 and b==0 for _,a,b in n); print(len(n),'filters',open(o+'A4_integration.log').read().strip())
c=set(re.findall(r"thread 'control_plane::tests::(\S+)'",open(o+'A9_crates.log',errors='replace').read())); print(c)
ok&=c=={'sup_l5b_crash_test_binary_and_staging_are_test_gated','sup_l6b_runtime_handoff_markers_and_guardrails_are_wired'}
print('PHASE_A','ok' if ok else 'fail',len(rc)); sys.exit(not ok)
P
bash $E/q2/carry.sh $Q/lane2 $C $Q/outB $Q/carry; crc=$?; echo "carry rc=$crc"
J="P2_verbose:riscv64"; [ $crc = 0 ] || J="$J T_settle:riscv64 T_settle:x86_64 T_settle:aarch64"
export JOBS="$J W_life:riscv64 W_fd:riscv64 P2_verbose:aarch64 P2_verbose:x86_64 W_life:x86_64 W_fd:x86_64 W_life:aarch64 W_fd:aarch64 SMP1_core:x86_64" DEST=B2
mkdir -p $Q/outB2; for l in lane1 lane2; do setsid bash $E/q2/phaseB.sh /home/user/YARM $C $Q/$l $Q/outB2 /home/user/wt-evidence >$Q/$l.b2.out 2>&1 & sleep 2; done; echo "lanes started $(date -u +%T)"
