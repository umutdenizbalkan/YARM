set -u
cd /home/user/wt-ci; export CARGO_TARGET_DIR=/home/user/ci/target RUST_MIN_STACK=16777216
cargo test --features posix-compat --no-run --message-format=json 2>/dev/null | python3 -c "
import sys,json
for l in sys.stdin:
    d=json.loads(l)
    if d.get('reason')=='compiler-artifact' and d.get('executable') and d['profile']['test']: print(d['target']['kind'][0],d['target']['name'],d['executable'])" > /home/user/ci/posix.bins
P=$(awk '$2=="yarm"&&$1=="lib"{print $3}' /home/user/ci/posix.bins | head -1); D=$(cat /home/user/ci/libbin)
echo "$P $D"
( time timeout 3000 $D --test-threads=1 ) > /home/user/ci/par/d-serial.log 2>&1 &
( time timeout 3000 $P --test-threads=1 ) > /home/user/ci/par/p-serial.log 2>&1 &
wait
for i in 1 2; do ( time timeout 1200 $P ) > /home/user/ci/par/p$i.log 2>&1; done
( time python3 /home/user/ci/ppt.py $P 4 ) > /home/user/ci/par/p-ppt.log 2>&1
