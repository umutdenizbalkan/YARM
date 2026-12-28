<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# The base

- `base-reproduction.txt.gz`: the first run, on `cffc1446` with only the test harness added: 5 of 5 fail, at the
  assertions named in `../FINDINGS.md`.
- `after-A-only.txt.gz`: the same tests with only concern A repaired: A's pass, B's three still fail. The repairs are
  independent.
- `base-with-final-tests.txt.gz`: the final tests that the base can compile, on a clean `cffc1446`: 8 of 9 fail. The
  ninth is a regression test, not a reproducer.
- `shim.py BASE CANDIDATE [left-out tests]` makes that tree. It adds test-only code and changes no production line.
  Left out: three tests that call functions the base does not have, and two written after this run.
