# IPC-SEAL1 evidence

Audit of `IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL … result=fail`. The candidate is `wip/ipc-seal1`:
`ddcfb4f9` plus the doc-only commit `3b26ef59` (`doc/IPC_SEAL_AUDIT.md` and the
`KERNEL_UNLOCKING.md` record). No production change.

Archived boots are STREAMED from git and never copied here:
- `5c4350e` vfs-ring1r: qual-4 on three ports, qual-5 riscv64;
- `09adf0cf` storage-transport1 (history);
- `7fcaee4b` vfs-session1 (history).

The qual-4/qual-5 boots record source trees whose `src/` equals `ddcfb4f9:src`.

| path | what |
|---|---|
| `Q1-PREDECLARATION.md` | the checks and pass conditions, written before the run |
| `Q1-RESULT.md` | the run's outcome, per check |
| `DISPOSITIONS.md` | every finding and anomaly, with its source references |
| `sample.tsv` | the 37 predeclared boots (id, ref, blob path) |
| `tools/seal_extract.py` | one boot: the attestation family, each `ok()` condition recomputed, route markers |
| `tools/run_sample.py` | streams every sample boot from git through the extractor, with its binding and original grades |
| `tools/table.py`, `tools/doc_tables.py` | the TSV and the audit's markdown tables |
| `tools/q1_check.py` | Q1.3–Q1.5 pass conditions |
| `tools/d2_controls.py` | S6 mutation controls on the real D2 fixtures, against the UNMODIFIED checker |
| `tools/ack_model.py` | a transcription of one `DirectAckStore` slot plus the NR 6 restore: fixed scenarios M1–M6 and 20,000 random interleavings |
| `tools/q1.sh` | the Q1 runner (each check once) |
| `sample/`, `d2/` | checkpoint outputs (pre-Q1) |
| `q1/` | the Q1 run's outputs: hosted logs, `sample/`, `TABLE.tsv`, `S6_CONTROLS.tsv`, `ack_model.log`, `RESULTS.txt` |
| `SHA256SUMS` | the manifest of every file above |
