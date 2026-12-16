#!/usr/bin/env python3
"""Apply one IPC-LEASE1 negative control to a checkout (argv[1] = NC1..NC5, argv[2] = root)."""
import sys, os
nc, root = sys.argv[1], sys.argv[2]
def edit(p, a, b):
    p = os.path.join(root, p); s = open(p).read()
    assert s.count(a) == 1, (nc, p, a[:60]); open(p, 'w').write(s.replace(a, b))
STORE = 'src/kernel/direct_ack_store.rs'
if nc == 'NC1':   # pre-C2: a release on a consumed slot leaves it Consumed (restorable)
    edit(STORE, '''                    if slot.waiter() == waiter
                        && held_seq != Some(slot.seq.load(Ordering::Relaxed))''',
         '''                    if false
                        && slot.waiter() == waiter
                        && held_seq != Some(slot.seq.load(Ordering::Relaxed))''')
elif nc == 'NC2':  # identity-only receive checks: the wait generation is ignored
    edit('src/runtime.rs',
         'self.endpoint_waiter_receive_split_read(eidx, egen) == Some((identity, wait_generation))',
         'self.endpoint_waiter_receive_split_read(eidx, egen).map(|(i, _)| i) == Some(identity)\n            && wait_generation == wait_generation')
    edit('src/kernel/boot/ipc_state.rs',
         '''            || expected_wait_generation.is_some_and(|g| g != record.wait_generation)
        {
            return None;
        }
        let tcb = tcbs.iter_mut()''',
         '''        {
            return None;
        }
        let _ = expected_wait_generation;
        let tcb = tcbs.iter_mut()''')
elif nc == 'NC3':  # legitimate restore disabled
    edit(STORE, '''    pub(crate) fn restore(&self, seq: u64) -> bool {
        if seq == 0 {''', '''    pub(crate) fn restore(&self, seq: u64) -> bool {
        if seq == 0 || seq != 0 {''')
elif nc == 'NC4':  # restore ignores the publication sequence
    # anchored inside `restore` (retire_consumed has the same predicate and must stay exact)
    edit(STORE, '''            // BL3c: the exchange is of the exact word whose sequence was matched, so a slot
            // recycled in between is never re-armed with a superseded publication.
            let observed = slot.word();
            if word_state(observed) == SLOT_CONSUMED
                && slot.seq.load(Ordering::Relaxed) == seq
                && slot''', '''            // BL3c: the exchange is of the exact word whose sequence was matched, so a slot
            // recycled in between is never re-armed with a superseded publication.
            let observed = slot.word();
            if word_state(observed) == SLOT_CONSUMED
                && slot''')
elif nc == 'NC5':  # C4's publication: verify in one IPC-lock section, commit after leaving it
    MOD = 'src/kernel/boot/mod.rs'
    for who in ('server', 'caller'):
        edit(MOD, f'''    under_live_receive(index, &mut |live| {{
        let Some(reservation) = reservation.take() else {{
            return;
        }};
        if live != Some(({who}, receive_generation)) {{''',
             f'''    let mut observed = None;
    under_live_receive(index, &mut |live| observed = Some(live));
    let mut decide = |live: LiveReceive| {{
        let Some(reservation) = reservation.take() else {{
            return;
        }};
        if live != Some(({who}, receive_generation)) {{''')
    edit(MOD, '''    });
    // A section that never ran the decision leaves the reservation unresolved: cancel it.''',
         '''    };
    if let Some(live) = observed {
        decide(live);
    }
    // A section that never ran the decision leaves the reservation unresolved: cancel it.''')
    edit(MOD, '''    });
    if let Some(reservation) = reservation.take() {
        ipcreply_direct_ack::cancel(reservation);''',
         '''    };
    if let Some(live) = observed {
        decide(live);
    }
    if let Some(reservation) = reservation.take() {
        ipcreply_direct_ack::cancel(reservation);''')
else:
    sys.exit('unknown control')
print(f'{nc} applied')
