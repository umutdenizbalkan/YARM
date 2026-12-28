for t in "x86_64 x86_64-yarm-none/x86-none" "aarch64 aarch64-yarm-none/aarch64-none" "riscv64 riscv64gc-unknown-none-elf/release"; do set -- $t; echo "== $1"
for l in base cand; do echo "$l $(size $l/$2/kernel_boot | tail -1 | awk '{print "text="$1,"data="$2,"bss="$3}')"; done
for l in base cand; do readelf -SW $l/$2/kernel_boot | grep -c stack_sizes; llvm-readobj --stack-sizes --demangle $l/$2/kernel_boot 2>/dev/null | python3 -c "
import sys,re
t=sys.stdin.read()
for f,s in re.findall(r'Functions: \[(.*?)\]\s*Size: (0x[0-9A-Fa-f]+)',t):
    print(int(s,16),re.sub(r'::h[0-9a-f]{16}','',f))" | sort > $l.$1.stack; wc -l < $l.$1.stack; done
done
