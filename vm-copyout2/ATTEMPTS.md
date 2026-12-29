<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Copyright 2026 Umut Deniz Balkan -->
# Attempts

Nothing here was rerun until it passed. Each failure has a cause and a change.

## Development (incremental builds; not qualification)

| Attempt | Outcome | Cause and change |
|---|---|---|
| first hosted builds | not finished | cold builds longer than my command limit; run in the background |
| first tests | wrong tests | sixteen real clones exceed the limit of address spaces; NR 7 was sent under another task's CPU binding; one test read memory in two holds and tripped over its own second hold |
| witness, first build | `E0730` | a pattern on an array of unknown length in the new code of the witness |
| boots 1, two CPUs, each port | witness case `RECV` reports a failure, kernel lines correct | my expectations were wrong: a valid recv-v2 has status 1, the two opcode bytes stay in the payload of a message without a capability, and the grant was sent without its flag. Both trees got the corrected witness |
| boots 2, two CPUs, each port (`dev/*-2`) | `RECV` ok on all three; runner rc 1 | expected: the runner still had the old grader, which does not know the new forks. Regraded with the new one: ok, no rule failed |
| boot, three CPUs (`dev/x86_64-smp3-1`) | pass, rc 0 | – |
| base, same witness, each port (`baseline/live/`) | fails `RECV`, and `CORE` and `DONE` with it | intended: 15 of 16 receives lose their message |
| base, final hosted tests (`baseline/hosted/`) | 3 pass, 20 fail | intended. `a_replaced_endpoint_is_not_read` fails there for R1, not for D2. D2 has a run of its own (`baseline/d2/`) |
| self-test of the grader on the new fixtures | one old mutation did nothing | two old mutations of ORDER expected two lines of one unwind to be neighbours; another CPU's line came between. The mutations allow that now; the rule was not touched |
| `yarm` suite 1 | 7517 of 7521 | four guards that quote source: the mint's signature, the deferred copy of Phase A (two), and the list of files that make notifications |
| `yarm` suite 2 (`dev/suite-2.txt.gz`) | 7520 of 7521 | the guard on notifications did not know the `#[path]` line of a test module. The exact declaration is asserted now |
| hosted tests on the first commit, `652bfcff` | 23 of 23 | – |
| CI on `652bfcff` | both workflows pass | not used for the qualification: another commit followed |
| witnesses of queued capabilities (three ports), lease (x86_64), D2 settlement (RISC-V) (`dev/ipc/`) | pass | – |

## Trials of the negative controls

| Trial | Outcome | Cause and change |
|---|---|---|
| 1, fourteen controls on `652bfcff` (`dev/control-trials/trial-1.txt`) | twelve fail as intended; `envelope_kept` and `prepares_the_whole_buffer` **pass** | two gaps in my tests. Nothing looked at the envelopes of messages that were taken, and no buffer was longer than its message. Both are asserted now (commit `6613870d`: tests and one sentence, no kernel change) |
| hosted tests again | candidate 23 of 23; base 3 of 23, as before | – |
| 2, those two controls on `6613870d` | both fail as intended | – |

## Qualification

| Attempt | Outcome |
|---|---|
| 1, candidate `6613870d`, 05:33:03 to 05:55:35 UTC | every step and every control as expected; `results/verdict.txt`: failures=0 |
| 1, the boots of the first addendum, 05:55:46 to 06:04:23 UTC | pass on each port |

Two omissions in my plan were found while it ran and before their results: no boot had a waiting sender, and a comment in a test was
wrong. Both are in the addenda of `PREDECLARATION.md`. My first draft of the results also said that an empty queue with a waiting sender cannot occur.
`TRANSACTION.md` says why it can, and `a_waiting_sender_goes_on` tests it (`drained`).
