<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->

# Fixtures staged into every QEMU initramfs

| file | archive path | served as | contents |
|---|---|---|---|
| `vfs-fixture.bin` | `etc/vfs-fixture` | `/initramfs/etc/vfs-fixture` | 300 bytes, `byte[i] = (i * 131 + 43) mod 256`; sha256 `97056678793b338e860d6ebb2ffa74d2f86005ddf2415958836ba0626e00f008` |

`vfs-fixture.bin` is the VFS-CORRECT1A read fixture (`doc/VFS.md`, *Inline read
completions*): longer than one inline read completion (`VFS_INLINE_READ_MAX` = 104 bytes), with
every byte computable from its offset, so a reader can check what it received without trusting
the reply that carried it. Later VFS passes compare against the same bytes. Regenerate with:

```sh
python3 -c "open('scripts/fixtures/vfs-fixture.bin','wb').write(bytes(((i*131+43)&0xFF) for i in range(300)))"
```

# Hosted-test fixtures (never staged)

These directories are read by hosted tests and scripts only; no build stages them into an image.

| directory | read by | contents |
|---|---|---|
| `d2-publish-race/` | `scripts/check-d2-publish-race.py --self-test`, `tests/d2_publish_race_checker.rs` | IPC-D2-RULE1: verbatim extracts of the six archived split-route publish races; VFS-LIFETIME1 adds `riscv64-cap-reply.txt` (a race whose delivered call is answered by a capability-bearing reply, which commits its terminal in the post-work settle); IPC-D2-SETTLE1 adds `aarch64-queued-reply.txt` (the IPC-LEASE1 qual-1 AArch64 race whose call is answered by a queued reply, `IPC_REPLY_QUEUED_SPLIT_OK`; provenance in its header) |
| `riscv-workload/` | `tests/riscv_split_census.rs` | RISCV-STRICT1: the lines the RISC-V core smoke's split census and `/ram` registration obligation read, from three archived strict SMP2 boots (default core, `wide` fd witness, `wide` 1B witness); VFS-LIFETIME1 adds `lifetime-witness.txt` (a dev SMP2 lifetime-witness boot, with its `VL1_` records); STORAGE-TRANSPORT1 adds `storage-transport-witness.txt` (a strict dev SMP2 storage-witness boot, with its `ST1_` records and both NR 6 post-work routes: blkcache's parked call and a call delivered to a receiver on another CPU); provenance and sampling in each header; VM-SHARED2 adds `vm-shared2-witness.txt` (a strict SMP2 dev boot of the fork-exclusion witness). |
| `vm-shared2/` | `scripts/grade-vm-shared2-witness.py --self-test` | VM-SHARED2: the lines the fork-exclusion grader reads, from one passing strict SMP2 dev boot per architecture. The self-test grades each as passing and then each of its mutations as failing the rule that owns it. |
| `ipc-residual2-park/` | `scripts/grade-ipc-residual2-park-witness.py --self-test` | VM-COPYOUT2A: the lines the grader of the full-endpoint witness reads, from one passing dev boot per architecture. The self-test grades each as passing, and each of its mutations as failing the rule that owns it. |
