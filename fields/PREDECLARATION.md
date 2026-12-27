# IPC-D2-SETTLE1 field-parsing correction — predeclaration

Pushed before the corpus replay of this candidate.

- Baseline: dev `362da202`, checker sha256 `f6782ac3e7e586b8efc2534732f6bb7fcaeb711b978cd2e0b07c066a94089ca6`.
- Candidate: `1d7f3481` (`wip/ipc-d2-settle1`), the user-supplied `fields.patch` (sha256
  `5a02ff600ea8649af704125795f7e7e9a44c4382decdb2a32c27e9e3987d69df`), checker sha256
  `8fd1f4a339ac31d2c72883e9662a4c89f2329c3542f55db71e88e38e26b1a0b3`.
- Corpus: `predeclare/corpus.tsv` (1144 unique blobs), unchanged.
- Command: `python3 -I tools/replay.py ds <baseline> <candidate> predeclare/corpus.tsv out.jsonl 3`.
- Expected: no change in any verdict, finding, race attribution, terminal or commit line, and no
  crash. Any difference is investigated and reported.
- Already observed (not corpus): self-test `cases=192`; the 15 new field controls are 15/15 gaps
  on the baseline and 0 on the candidate (`controls_prev.tsv`, `controls_new.tsv`).
