# IPC-D2-SETTLE1 — run dispositions

| run | candidate | outcome | disposition |
|---|---|---|---|
| replay 16:37:10–16:38:10Z | f5dcfabd | stopped at 153/1144 blobs (`superseded/`) | Superseded, not failed. f5dcfabd read an unreadable capability settle as "no commit", contrary to its own S6 rule. The run's 153 rows changed no verdict; its one message delta (`e7430e68`) is wording only and recurs in the qualifying run. See `predeclare/AMENDMENT1.md`. |
| `d2_controls.py` on the full candidate tree | f5dcfabd | tool error: `StopIteration` on `aarch64-queued-reply.txt` | Limitation of the archived IPC-SEAL1 tool: it looks for the call's enqueue only before the race. Rerun on the candidate checker plus its four original fixtures, with 0 GAP. The tool was not modified. |
| replay 16:39:34–16:52:03Z | ed48b0ee | complete: 1144/1144, as predeclared | Qualifying run; see `RESULT.md`. |

No other run was started. No run was repeated to change an outcome.
