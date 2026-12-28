cd /home/user/build/vr1/size
for a in x86_64 aarch64 riscv64; do bash build.sh base /home/user/wt/vr1szb $a; bash build.sh cand /home/user/wt/vr1suite $a; done
for t in "x86_64 x86_64-yarm-none/x86-none" "aarch64 aarch64-yarm-none/aarch64-none" "riscv64 riscv64gc-unknown-none-elf/release"; do set -- $t; for l in base cand; do
python3 -I - $l $1 $l/$2/kernel_boot <<'P'
import subprocess,sys,struct,re
l,a,f=sys.argv[1:]
s=[x for x in subprocess.run(['nm','-S',f],capture_output=True,text=True).stdout.splitlines() if x.endswith(' VS2_SIZES')]
ad=int(s[0].split()[0],16)
for x in subprocess.run(['readelf','-SW',f],capture_output=True,text=True).stdout.splitlines():
    m=re.match(r'\s*\[\s*\d+\]\s+(\S+)\s+PROGBITS\s+(\w+)\s+(\w+)\s+(\w+)',x)
    if m and int(m[2],16)<=ad<int(m[2],16)+int(m[4],16):
        d=open(f,'rb').read(); o=int(m[3],16)+ad-int(m[2],16); v=struct.unpack('<8Q',d[o:o+64])
        print('SIZES',l,a,dict(zip(('object','envelope','aspace','memory_subsystem','ipc_subsystem','kernel_state','tcb','align'),v)))
P
done; done > sizes.txt 2>&1
echo done >> sizes.txt
