VFS-FORK1 baseline reproduction of VR1-F1 (x86_64, strict, SMP2, ring-quiet)

Tree: 65c0d18 plus the uncommitted witness diff (worktree.diff), byte-identical to commit
769f931 (wip/vfs-fork1): witness case LIFE_FORK_WINDOW + FORKWIN grader rule, baseline runtime.
Runner: ../repro.sh x86_64. rc=1, 115 s.

Result: the case ran (forked=1, pre-fork exact pre=1) and reproduced every predicted defect:
  VR1_LIFE case=forkwin st=0 forked=1 pre=1 w=0 file=1 r=0 dest=1 cw=0 cursor=2
    w=0 file=1     post-fork registered WRITE reported success; the file received the window's
                   stale bytes (pattern Q written before the fork), not P1 written after it
    r=0 dest=1     post-fork registered READ reported success; the parent's window still holds
                   its sentinel S (the backend wrote into the original object)
    cw=0 cursor=2  cursor WRITE accepted, cursor advanced by 64
  VF1_FORKWIN ring=0 pool=0 lease=0 fresh=1 fresh_ring=1 cleanup=127
              d_created=2 d_accepted=2 d_refused_owner=2
    ring=0         a new ring was created on the pre-fork control window
    pool=0         a new pool adopted a pre-fork window
    lease=0        a pre-fork lease was accepted on a ring built after the fork
    d_refused_owner=2  the child's WRITE and READ reached the backend (one IPC each) and were
                   refused NOT_OWNER (13) there: VF1_FORKWIN_CHILD write=13 read=13
  fresh=1 fresh_ring=1: windows registered after the fork carried exact bytes (expected).
  VP1_CHECK name=r_forkwin ok=0.

Grade (grade-perf.txt): 5 failures, all FORKWIN or SEAL (the r_forkwin check);
every other ring rule passed. This is the expected baseline outcome, not a qualification run.
