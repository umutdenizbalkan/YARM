# RISCV-CENSUS2 — Q1 result: PASSED (candidate `a8221de`)

The criteria are those of Q1-PREDECLARATION.md (evidence `926a58d`), unchanged. The runner is
`tools/q1.sh`, one autonomous pass from 16:38:44Z to 16:43:56Z. Raw output is in `q1/`.

| step | criterion | result |
|---|---|---|
| 1 | census Rust tests, all pass, >= 40 | 40 passed, 0 failed (`step1-cargo.txt`) |
| 2 | self-test `result=ok`, >= 257 cases | `result=ok cases=257` (`step2-selftest.txt`) |
| 3 | syntax, fmt, scope guard, fixture subsequence | all ok, no FAIL line (`step3-guards.txt`) |
| 4 | focused new tests present and passing | they are part of 1 and 2: the §8 adversarial set with reasons, binding authority, VS1 negatives |
| 5 | differential replay, 120 boots | 0 verdict, 0 rule-attribution and 0 failure-count differences; no NO_EVIDENCE/NO_PROFILE row (`COMPARE.tsv`, `COMPARE-summary.txt`) |

**Step 5 detail:**
- Census: 68 pass and 52 fail, on both the baseline and the candidate.
- Registration: 0 failures on both.
- Every negative control the baseline rejects is still rejected, with the same rule set:
  - nc-ring-bell-per-op, nc-ring-drop-cqe, nc-ring-dup-cqe and nc-ring-lost-wake (x4 runs);
  - the nc-direct-relay and nc-sync-router pairs;
  - the k2dev3 nc-f16-leak;
  - the qual-1 and qual-3r nc-sync-settle-refuse.
- The controls the baseline accepted stay accepted, as their qualifications intended:
  - qual-4 nc-sync-settle-refuse (the refusal control with its proven injected refusal);
  - nc-sync-settle-unrelated;
  - qual-3 N_nc-f16-leak;
  - N_trace_leak, N_wrong_bytes.

**Step 6 observations (not criteria).** Each figure is per boot, for census plus registration.
"Peak RSS" is the largest descendant process.
- Summed replay time: 1653 s (baseline) → 1077 s (candidate).
- Largest peak RSS: 1878 MB → 605 MB (`39f027f` qual-1r1 P2_verbose).
- The three other verbose perf boots: about 1.18 GB → 0.39 GB, and about 41 s → 13.5 s.
- The W_1b boots (123–387 MB raw logs) cost about the same. Their time is the shell's
  per-class `rg -c` over the whole log, which the candidate keeps, and their RSS (about 0.4 GB)
  is not Python's.
- Wall time of the whole Q1 replay with `-j 4`: about 4.5 minutes.
