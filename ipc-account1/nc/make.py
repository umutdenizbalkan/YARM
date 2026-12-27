"""Write one mutation of the candidate into a clean worktree. usage: make.py <worktree> <NC name>"""
import sys
wt,nc=sys.argv[1:]
M={
# a successful restore is not counted
'NC1_omit_restore':('src/kernel/direct_ack_store.rs','                self.restores.fetch_add(1, Ordering::Relaxed);\n',''),
# a refused restore is credited
'NC2_credit_refused':('src/kernel/direct_ack_store.rs','''                return true;
            }
        }
        false
    }

    /// The committed (or already consumed)''','''                return true;
            }
        }
        self.restores.fetch_add(1, Ordering::Relaxed);
        false
    }

    /// The committed (or already consumed)'''),
# the NR 7 refusal is charged to `failed` again
'NC3_double_charge':('src/kernel/syscall_split.rs','        // IPC-ACCOUNT1 / IPC-SF03: the caller already charged','        crate::kernel::direct_ipc_counters::REPLY.note_failed(err);\n        // IPC-ACCOUNT1 / IPC-SF03: the caller already charged'),
# the reverse-link refusal is reported as a full record table again
'NC4_conflate_causes':('src/kernel/ipccall_direct_txn.rs','return Err(IpcCallDirectError::ReverseLinkUnavailable);','return Err(IpcCallDirectError::RecordFull);'),
# the store's refusal is reported as a re-arm
'NC5_conflate_outcomes':('src/kernel/ipccall_direct_txn.rs','            LeaseRearm::Refused\n','            LeaseRearm::Rearmed\n'),
}
p,a,b=M[nc]; p=wt+'/'+p; s=open(p).read(); assert s.count(a)==1,(nc,s.count(a)); open(p,'w').write(s.replace(a,b))
