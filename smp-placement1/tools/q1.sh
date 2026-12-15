#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SMP-PLACEMENT1 Q1 (offline). Usage: q1.sh <candidate-worktree> <yarm-repo> <evidence-dir> <untracked.sha256>
set -uo pipefail
cand=$1 repo=$2 ev=$3 snap=$4
fail=0
ok()  { echo "Q1.$1 PASS $2"; }
bad() { echo "Q1.$1 FAIL $2"; fail=1; }

# 1. no behaviour change
ns=$(git -C "$cand" diff --name-status 4a5a5cc HEAD)
if [ "$ns" = $'M\tdoc/KERNEL_UNLOCKING.md\nA\tdoc/SMP_PLACEMENT_AUDIT.md' ]; then
  removed=$(git -C "$cand" diff 4a5a5cc HEAD -- doc/KERNEL_UNLOCKING.md | grep -c '^-[^-]' || true)
  [ "$removed" = 0 ] && ok 1 "only the two docs; KERNEL_UNLOCKING append-only" || bad 1 "$removed removed lines"
else
  bad 1 "diff: $ns"
fi

# 2. doc gate
(cd "$cand" && bash scripts/check-contract-doc-enforcement.sh >/dev/null 2>&1) && ok 2 "check-contract-doc-enforcement.sh rc=0" || bad 2 "doc gate failed"

# 3. source scan reproduces
tmp=$(mktemp -d)
bash "$ev/tools/source_scan.sh" "$cand" "$tmp" >/dev/null
if diff <(tail -n +2 "$tmp/SUMMARY.txt") <(tail -n +2 "$ev/source-scan/SUMMARY.txt") >/dev/null; then ok 3 "summary identical"; else bad 3 "summary differs"; fi

# 4. hosted tests apply: candidate src/crates equal 4a5a5cc
if git -C "$cand" diff --quiet 4a5a5cc HEAD -- src crates Cargo.toml Cargo.lock && grep -q '^test result: ok. 89 passed; 0 failed' "$ev/hosted/H1_targeted_scheduler_tests.log"; then
  ok 4 "89/89 on 4a5a5cc; candidate src/crates identical"; else bad 4 "hosted"; fi

# 5. extraction reproduces
for pair in "5c4350e:vfs-ring1r/evidence/qual-5/W_1b_riscv64/boot.log.gz:5c4350e_vfs-ring1r_evidence_qual-5_W_1b_riscv64" \
            "5c4350e:vfs-ring1r/evidence/qual-4/T_settle_x86_64/boot.log.gz:5c4350e_vfs-ring1r_evidence_qual-4_T_settle_x86_64"; do
  IFS=: read -r ref path name <<<"$pair"
  git -C "$repo" show "$ref:$path" | gzip -dc | python3 -I "$ev/tools/placement_extract.py" > "$tmp/x.json"
  python3 -I - "$tmp/x.json" "$ev/sample/$name.json" <<'EOF' && ok 5 "$name identical" || bad 5 "$name differs"
import json, sys
a = json.load(open(sys.argv[1])); b = json.load(open(sys.argv[2]))
keys = [k for k in a]  # the extractor's own fields; run_sample adds provenance fields to b
sys.exit(0 if all(a[k] == b[k] for k in keys) else 1)
EOF
done

# 6. references resolve
python3 -I - "$cand" "$repo" "$ev" <<'EOF' && ok 6 "every path:line and commit resolves" || bad 6 "unresolved reference"
import os, re, subprocess, sys
cand, repo, ev = sys.argv[1], sys.argv[2], sys.argv[3]
doc = open(os.path.join(cand, "doc/SMP_PLACEMENT_AUDIT.md")).read()
files = {}
for root in ("src", "crates", "doc", "scripts"):
    for dp, _, fs in os.walk(os.path.join(cand, root)):
        for f in fs:
            p = os.path.relpath(os.path.join(dp, f), cand)
            files.setdefault(os.path.basename(p), []).append(p)
bad = []
n = 0
cur = None
for m in re.finditer(r"`([A-Za-z0-9_./-]+\.(?:rs|md|sh))(?::(\d+)(?:-(\d+))?)?`|`:(\d+)(?:-(\d+))?`", doc):
    if m.group(1):
        name = m.group(1)
        if name.startswith("tools/"):  # an evidence-branch path (smp-placement1/tools/)
            if not os.path.exists(os.path.join(ev, name)):
                bad.append("evidence " + name)
            cur = None
            continue
        cands = [name] if os.path.exists(os.path.join(cand, name)) else files.get(os.path.basename(name), [])
        cands = [c for c in cands if c.endswith(name)]
        if not cands:
            bad.append(name); continue
        cur = cands
        line = m.group(3) or m.group(2)
    else:
        line = m.group(5) or m.group(4)
        if cur is None:
            continue
    if line:
        n += 1
        if not any(sum(1 for _ in open(os.path.join(cand, c), "rb")) >= int(line) for c in cur):
            bad.append(f"{cur[0]}:{line}")
shas = set(re.findall(r"`([0-9a-f]{7,8})`", doc))
for s in shas:
    if subprocess.run(["git", "-C", repo, "cat-file", "-e", s + "^{commit}"], capture_output=True).returncode:
        bad.append("commit " + s)
print(f"   refs checked={n} commits checked={len(shas)} unresolved={bad}")
sys.exit(1 if bad else 0)
EOF

# 7. hygiene
st=$(git -C "$repo" status --porcelain --untracked-files=all)
want=$(cd "$repo" && ls doc/YARM_*.md | sed 's/^/?? /')
if [ "$st" = "$want" ] && (cd "$repo" && sha256sum -c --quiet "$snap"); then ok 7a "seven recovery docs untracked and unchanged"; else bad 7a "recovery docs"; fi
if git -C "$cand" diff 4a5a5cc HEAD | grep -E '^\+' | grep -qiE 'claude-(opus|sonnet|haiku|fable)|opus 5|sonnet 5|@gmail|umutdenizbalkan@'; then
  bad 7b "identifier or e-mail in candidate diff"; else ok 7b "no model identifier or personal e-mail in the candidate diff"; fi
if grep -rqiE 'claude-(opus|sonnet|haiku|fable)|@gmail|umutdenizbalkan@' "$ev" --exclude-dir=.git --exclude=q1.sh; then
  bad 7c "identifier or e-mail in evidence"; else ok 7c "none in evidence files"; fi
rm -rf "$tmp"
[ $fail = 0 ] && echo "Q1 RESULT: PASSED" || echo "Q1 RESULT: FAILED"
exit $fail
