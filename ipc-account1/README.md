# IPC-ACCOUNT1 evidence

Baseline `c1b2c301`, candidate `31a00e4e`, docs-only record `e5189770`. Start at `q2/DISPOSITIONS.md`.

- `PREDECLARATION.md`: plan, pass rules and both addenda, in the order they were pushed.
- `baseline/`: the new tests failing on the baseline's behaviour. `nc/`: negative controls.
- `q2/`: phase A runs, boots, input hashes, image identity. Each boot has its raw log (`boot.log.gz`).
- `docs-record/`: hosted suites and guards on the docs-only record.
- `tools/`: scanner, sharded test runners, summary.
- Check: `sha256sum -c MANIFEST.sha256` in this directory. The manifest does not list itself.
