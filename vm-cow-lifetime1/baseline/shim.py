#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Umut Deniz Balkan
"""shim.py BASE CANDIDATE: put the candidate's test files into a clean base tree. It adds one
test-only pause and one test module and changes no production line."""
import sys, shutil, pathlib
base, cand = map(pathlib.Path, sys.argv[1:3])
B = "src/kernel/boot/"
for d in ("cow_lifetime_tests", "cow_order_tests"):
    (base / B / d).mkdir(exist_ok=True)
    shutil.copy(cand / B / d / "tests.rs", base / B / d / "tests.rs")
shutil.copy(cand / B / "fork_exclusion_tests/tests.rs", base / B / "fork_exclusion_tests/tests.rs")
def sub(p, a, b):
    s = (base / p).read_text(); assert s.count(a) == 1, (p, a); (base / p).write_text(s.replace(a, b))
sub(B + "mod.rs", '#[cfg(test)]\n#[path = "cow_order_tests/tests.rs"]\n',
    '#[cfg(test)]\n#[path = "cow_lifetime_tests/tests.rs"]\nmod cow_lifetime_tests;\n#[cfg(test)]\n#[path = "cow_order_tests/tests.rs"]\n')
sub(B + "cow_clone.rs", "        /// The page was found shared; its bytes are not read yet.\n",
    "        /// The page was found shared. No CPU has been asked about it.\n        Observed,\n        /// Its bytes are not read yet.\n")
sub("src/runtime.rs", "        // (3b) no lock — nothing has changed yet, so an unanswered request refuses cleanly.\n",
    "        #[cfg(test)]\n        crate::kernel::boot::cow_hook::at(crate::kernel::boot::cow_hook::Step::Observed);\n        // (3b) no lock — nothing has changed yet, so an unanswered request refuses cleanly.\n")
