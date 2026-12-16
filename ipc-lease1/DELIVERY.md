# IPC-LEASE1 delivery

- Qualified candidate: C5 `7aa2ea3160176a41378f85197b347d0dabad1fda`. qual-2 PASSED
  (`q2/QUAL2_RESULT.md`).
- Docs commit: C6 `0f5a7991daab942858422f93e94c650907c53fb9`.
  - `git diff --stat 7aa2ea31 0f5a7991` touches only `doc/IPC.md`, `doc/IPC_SEAL_AUDIT.md`,
    `doc/KERNEL_UNLOCKING.md` and `doc/STATUS.md`.
  - The Phase A guards were re-run on clean C6 (`q2/C6/`, `q2/guards_c6.sh`): A5, the seven A6
    guards, `cargo fmt --check`, A8 and `lease1_` (23/23), all rc 0.
- Remote dev `claude/yarm-kernel-unlock-u0-f2zh8p` was re-checked just before the update: it was
  `3b26ef59`, an ancestor of C6.
- Dev was fast-forwarded `3b26ef59..0f5a7991`, with no force.
- `main`, earlier evidence branches and the work branch's history are unchanged. No PR was opened.
