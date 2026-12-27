#!/usr/bin/env bash
# The gates as they were at e5189770, on a scratch export of that tree. Shows what they miss.
set -u
T=$(mktemp -d); git -C "$1" archive e5189770fc692b095cb8302a64e259d91bb09724 | tar -x -C "$T"; cd "$T"
N=$T.bin; mkdir "$N"; IFS=:; for d in $PATH; do for f in "$d"/*; do b=${f##*/}; [ "$b" = rg ] || [ -e "$N/$b" ] || ln -s "$f" "$N/$b"; done; done; unset IFS
run(){ echo "== $1"; shift; "$@" > "$T.out" 2>&1; rc=$?; tail -n 2 "$T.out"; echo "exit=$rc missing_rg_lines=$(grep -c 'rg: command not found' "$T.out") io_errors=$(grep -c 'No such file\|os error 2' "$T.out")"; }
run "arch gate, clean tree, rg present" bash scripts/check-kernel-arch-boundary.sh
run "arch gate, clean tree, rg absent" env PATH="$N" bash scripts/check-kernel-arch-boundary.sh
cp src/kernel/ipc.rs "$T.ipc"; echo 'pub const IPC_REGISTER_WORDS: usize = 4;' >> src/kernel/ipc.rs
run "arch gate, forbidden IPC_REGISTER_WORDS, rg present" bash scripts/check-kernel-arch-boundary.sh
run "arch gate, forbidden IPC_REGISTER_WORDS, rg ABSENT (missed)" env PATH="$N" bash scripts/check-kernel-arch-boundary.sh
cp "$T.ipc" src/kernel/ipc.rs
run "ownership gate, clean tree, rg present" bash scripts/check-service-domain-ownership.sh
echo 'use yarm_fs_servers::fs::ramfs::service::RamFs;' >> crates/yarm-network-servers/src/network/netmgr/service.rs
run "ownership gate, FS internal in crates/yarm-network-servers, rg present (missed)" bash scripts/check-service-domain-ownership.sh
run "ownership gate, the same, rg absent (missed)" env PATH="$N" bash scripts/check-service-domain-ownership.sh
rm -rf "$T" "$T".*
