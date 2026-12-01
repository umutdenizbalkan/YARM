STORAGE-TRANSPORT1 replay of the saved dev boots through the changed checkers.

D2 publish-race checker (d2-replay.txt): check-d2-base.py is bae150be's, check-d2-candidate.py
is the candidate's (unchanged between 62e0f83b and 4ace5038). 16 boots.
  - 14 boots: ok under both.
  - devnc-nc-no-generation-x86_64: base defect (S6: record 0/337 "owes a reply and none was
    committed"), candidate ok. The caller (owner child 10010) exited after its call was delivered;
    the candidate's caller-exit terminal accounts for it (doc/AI_AGENT_RULES.md section 14.3).
  - dev1-riscv64: unverified under both. Its rollback line predates `receiver_tid=`, so rule W
    cannot tie the withdrawn call to the raced receiver; the checker falls back to U (no identity)
    as designed. Boots from the candidate kernel carry the field.

U9-RX4 terminal evaluator (u9-replay.txt), the four AArch64 dev boots:
  - base: all four rejected (timeout_commit 3-4: the witness's blkcache timeouts counted against
    tid 2's PM query).
  - candidate 62e0f83b ("candidate"): all four accepted. This exposed two gaps: dev1-dev3 lines
    carry no identity and were counted as nobody's; dev4's IPC_REPLY_TIMEOUT_OK lines were cut by
    the 192-byte printk record bound inside the identity ("record_genera").
  - candidate 4ace5038 ("candidate3(compact-ok-identity)"; the intermediate "candidate2" rows are
    the uncommitted first fix): all four rejected, by name: "every reply-timeout line must name its
    terminal ... N do not". Correct for these logs: their identities are absent or truncated.
    Qualification run 2 is the first live exercise of the compact OK-line identity.
    [Correction, after the fact: run 2 was stopped during its hosted steps, before any boot.
    Run 3 is the first live exercise, as the record says.]

D2 rule Q (d2q-replay.txt): every saved STORAGE-TRANSPORT1 boot log (66: the dev runs and every
boot of qualification runs 1, 3, 4 and 4b) through ded6ad60's checker (check-d2-ded6ad60.py) and
the rule-Q checker (check-d2-q.py). No verdict changed: 64 ok under both, 2 unverified under both.
  - qual-4b W_st1_riscv64: unverified under both. Its raced queued reply (tid 10010, endpoint 1)
    has no queue identity in that kernel's trace, and none can be recovered from the log, so rule
    Q has nothing to match and the race stays unverified. This is its retained original verdict.
  - dev1-riscv64: unverified under both, as before (rule W, see above).
The 4 archived IPC-D2 fixtures pass the rule-Q checker's self-test (105 cases).
