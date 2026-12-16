# IPC-ROLLBACK1 — delivery

- Docs-only record C4 `d6ef864c5faef1d3f5c0bcd9a562e26d349e8213` (`doc/IPC.md`,
  `doc/KERNEL_UNLOCKING.md`). `git diff --name-only fe88e936 d6ef864c` lists only `doc/`.
- Checks on C4:
  - seven guards rc 0;
  - `cargo fmt --check` rc 0;
  - full lib: 6891 passed, and the only failure is the inherited bl5b4. Some lib tests
    `include_str!` `doc/KERNEL_UNLOCKING.md`;
  - the six integration targets that read `doc/` pass (83 tests).
- Before the push:
  - remote dev was `0f5a7991daab942858422f93e94c650907c53fb9`;
  - both `0f5a7991` (baseline) and `fe88e936` (tested candidate) are ancestors of `d6ef864c`.
- Dev `claude/yarm-kernel-unlock-u0-f2zh8p` was fast-forwarded `0f5a7991..d6ef864c` with a normal
  push: no force, no deletion, no PR.
