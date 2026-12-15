# IPC-SEAL1 evidence (work in progress — checkpoint)

Audit of `IPC_DIRECT_PRODUCTION_QUIESCENT_SEAL … result=fail`. Candidate tree: `ddcfb4f9`
(no production change). Archived boots are STREAMED from git (`5c4350e` vfs-ring1r, `09adf0cf`
storage-transport1, `7fcaee4b` vfs-session1) and never copied here.

* `tools/seal_extract.py` — one boot (stdin) → the attestation family, every `ok()` condition
  recomputed, route markers, lease excess.
* `tools/run_sample.py`, `sample.tsv` → `sample/<id>.json`, `sample/TABLE.tsv`.
* `tools/d2_controls.py` → `d2/S6_CONTROLS.tsv` (unmodified D2 checker, real fixtures).
