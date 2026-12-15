# SMP-PLACEMENT1 — Q1 predeclaration (offline)

Audit-only stage (AI_AGENT_RULES §13.4): no boot, no smoke, no kernel rebuild. Q1 passes only if
every item below passes on the candidate (the `wip/smp-placement1` head).

1. **No behaviour change.** `git diff --name-status 4a5a5cc <candidate>` lists exactly
   `A doc/SMP_PLACEMENT_AUDIT.md` and `M doc/KERNEL_UNLOCKING.md`; the latter's diff only adds
   lines. No path under `src/`, `crates/`, `scripts/`, `tests/`, `build*`, `Cargo.*` changes.
2. **Doc gate.** `scripts/check-contract-doc-enforcement.sh` exits 0 on the candidate tree.
3. **Source-scan coverage reproduces.** `tools/source_scan.sh` on the candidate tree gives a
   `SUMMARY.txt` identical (apart from the revision line) to the committed one for `4a5a5cc`.
4. **Hosted scheduler tests.** The targeted run on `4a5a5cc` passed (89/89); the candidate's
   `src/` and `crates/` equal `4a5a5cc`'s, so it covers the candidate.
5. **Extraction reproduces.** Re-running the extractor on two committed sample boots (one
   production, one DIRECTED) gives byte-identical JSON.
6. **References resolve.** Every `path:line` and `path:line-line` reference in the audit names an
   existing file of the candidate tree with at least that many lines; every short commit named in
   the audit resolves in the repository.
7. **Hygiene.** The seven untracked `doc/YARM_*.md` recovery documents are still untracked and
   unmodified; no committed file contains a model identifier or a personal e-mail address.
