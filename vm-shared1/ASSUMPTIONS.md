# Model assumptions

- Python, sequential, deterministic; no randomness, no clock. One "step" is one locked section; other
  actors run only between steps. No hardware memory ordering.
- A page is 4 words. A frame belongs to one object. Capabilities are a set of object ids per process, so
  slot generations, rights attenuation and delegation links are not modelled (one release revokes all).
- A copy-on-write break always takes a new frame and a new object, as on the base.
- A stale translation on another CPU is one cached (frame, writable) pair per address.
- Freed frames are reissued first-in first-out and at once, which makes premature reuse visible.
- A backend is an ordinary process; "registration" is only known to it and to the client.
- c13's writer on the other CPU uses the cached translation. The base reaches the same refusal by rollback.
- c19 models the rejected snapshot option only. It says a racing copy can tear, not how often.
- c20 enumerates every interleaving of fork's 4 steps with 5 sibling actions, twice (shootdown
  acknowledged or not): 2 x C(9,5) = 252 paths.
- Expected values were written with the cases by the same author. The controls show that each rule is
  needed for its case. They do not show that the rules are complete.
- It cannot qualify a kernel: no page tables, entry limits, real concurrency or architecture.
