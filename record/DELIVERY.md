# IPC-D2-SETTLE1 — delivery

| item | value |
|---|---|
| tested candidate | `ed48b0ee5c26ebfab3fd5c6c43d565cfdede2f1e` (C1 `f5dcfabd` + C2 `ed48b0ee`) |
| docs-only record | `362da202bc553816a9f670d19120314861c8afde` (changes only `doc/KERNEL_UNLOCKING.md`, `doc/IPC_SEAL_AUDIT.md` vs ed48b0ee) |
| dev before | `d6ef864c5faef1d3f5c0bcd9a562e26d349e8213` (fresh remote check before the push) |
| dev after | `362da202`; fast-forward, normal push; d6ef864c, f5dcfabd and ed48b0ee are ancestors |
| main | `b81e03179fc8b5a0b069f9e5f5949a5b85888986` (unchanged) |
| delivered | 2026-12-16T16:56:57Z |

Record gates on 362da202 (this directory), all passed:
- the seven source/doc guards;
- `cargo fmt --check`;
- `cargo test --test doc_fragmentation_guard --test broad_lock_census_guard --test d2_publish_race_checker`
  (7 + 17 + 3);
- `cargo test --lib` filtered by the 45 tests that `include_str!` `doc/KERNEL_UNLOCKING.md`
  and the 5 that read `AI_AGENT_RULES.md` / `IPC.md`. The filters are substrings: 125 tests
  matched and passed, 6770 were filtered out.
