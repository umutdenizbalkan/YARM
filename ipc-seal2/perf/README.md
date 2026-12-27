# Cost of IPC-SEAL2, measured after the matrix

Not predeclared and not part of the verdict. x86_64 SMP2 `sync-quiet`, strict, every boot passed, images reused
within a comparison. `cmp.py ROOT LABELS N` prints a `compare.txt`: p50 per phase in microseconds.

| Directory | Compared | Finding |
|---|---|---|
| `perf` | base, candidate; 3 boots each, alternating | candidate slower by 2 to 6 %, `cal` 2 % faster |
| `perf2` | base, each commit A to D; 2 boots each, fixed order | A none; B, C and D 1 to 5 % (statx1 of B, 8.5 %, has one outlying boot) |
| `perf3` | base, candidate (D) under `-icount shift=3,sleep=off`; 1 boot each | 0.06 % more instructions per operation |
| `perf4` | candidate first, then placebo (P), then base; 3 boots each | candidate 1 to 7 % slower; placebo 3 to 6 % slower |

The placebo is the base with a gap in the linker script (`perf4/placebo.patch`): same code, moved, and the
candidate's text size. It is as slow as the candidate, so code placement alone is enough to produce the
difference under emulation. Two earlier placebo builds never booted: one put the padding where the FP/SIMD check
rejects data, one failed on an empty `build.rs` made by mistake.

D is `6e4019fc`, base is `8671981e`. Image hashes for `perf4`: `perf4/images.txt`.
