# Development witness boots (not qualification)

These boots come from the uncommitted C4 working tree on top of C3 `83d679e2`, during witness
development. They are kept as history only. Qualification uses fresh images from the committed
candidate (see `../PREDECLARATION.md`).

| Port | Verdict | Notes |
|---|---|---|
| x86_64 | ok: 4/4 cross-CPU windows, A retired, delayed restore refused, B published with 0 fuse refusals, stale drain declined (WouldBlock) with B's lease intact, `ep_live=0`, censuses ok | Ran before the seal gained `delivered=` and before the grader self-test existed |
| aarch64 | ok, same shape | Its witness lines are the grader's self-test fixture |
| riscv64 | ok, same shape | |

The first x86_64 attempt did not build. The init cell passed the opcode as `Message::new`'s first
argument, which is the sender TID. The fix was `Message::with_header(0, op, 0, None, app)`.
