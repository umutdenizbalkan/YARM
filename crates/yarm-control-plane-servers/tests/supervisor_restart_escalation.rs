// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Umut Deniz Balkan

//! CI-RESTORE1: a service that keeps failing is denied another restart and escalated.
//!
//! The kernel used to count denied restarts and message the supervisor at a threshold
//! (`restart_denial_escalates_to_supervisor_every_threshold`, removed with that mechanism when the
//! supervisor took over restart policy). The kernel half that remains, refusing a wrong or used
//! restart token, is `kernel::boot::tests::restart_task_makes_task_runnable_with_new_token`; the
//! threshold is `SupervisorService::handle_task_exit`, driven here through its public ops trait.

use yarm_control_plane_servers::control_plane::init::{
    CoreServiceKind, CoreServicePolicyTable, InitFaultHandoff,
};
use yarm_control_plane_servers::control_plane::supervisor::service::{
    SupervisorDecision, SupervisorOutboundMessageOps, SupervisorService, SupervisorTaskExitOps,
};
use yarm_ipc_abi::supervisor_abi::{
    InitAlert, InitAlertKind, SUPERVISOR_OP_INIT_ALERT, TaskExitedEvent,
};
use yarm_user_rt::capability::CapId;
use yarm_user_rt::ipc::Message;
use yarm_user_rt::runtime::KernelIpcError;
use yarm_user_rt::time::TickDuration;

const VFS_TID: u64 = 3;
const ALERT_CAP: CapId = CapId(14);
const WINDOW: u64 = 1_000;

#[derive(Default)]
struct Recorder {
    dead: Vec<u64>,
    sent: Vec<(CapId, u16, Vec<u8>)>,
}

impl SupervisorOutboundMessageOps for Recorder {
    fn ipc_send(&mut self, cap: CapId, msg: Message) -> Result<(), KernelIpcError> {
        self.sent.push((cap, msg.opcode, msg.as_slice().to_vec()));
        Ok(())
    }
    fn ipc_reply(&mut self, _cap: CapId, _msg: Message) -> Result<(), KernelIpcError> {
        panic!("a task exit is not a call: nothing to reply to");
    }
}

impl SupervisorTaskExitOps for Recorder {
    fn mark_task_dead(&mut self, tid: u64) -> Result<(), KernelIpcError> {
        self.dead.push(tid);
        Ok(())
    }
    fn task_restart_token(&self, _tid: u64) -> Option<u64> {
        None
    }
}

fn supervisor() -> (SupervisorService, u8) {
    let policies = CoreServicePolicyTable::baseline();
    let max = policies.vfs.max_restarts;
    assert!(max >= 1, "the baseline policy restarts VFS at least once");
    let handoff = InitFaultHandoff::new(
        4,
        CapId(10),
        CapId(11),
        CapId(12),
        ALERT_CAP,
        CapId(15),
        WINDOW,
    );
    let mut service = SupervisorService::new(1, handoff, policies);
    service
        .register_core_service(CoreServiceKind::Vfs, VFS_TID, 0, 0)
        .expect("register");
    (service, max)
}

fn exit(service: &mut SupervisorService, ops: &mut Recorder, token: u64) -> SupervisorDecision {
    service
        .handle_task_exit(
            ops,
            TaskExitedEvent {
                tid: VFS_TID,
                exit_code: 9,
                restart_token: token,
            },
        )
        .expect("decision")
}

#[test]
fn restart_denial_escalates_to_init_at_the_policy_threshold() {
    let (mut service, max) = supervisor();
    let mut ops = Recorder::default();
    for n in 1..=max {
        assert!(
            matches!(
                exit(&mut service, &mut ops, n.into()),
                SupervisorDecision::ScheduledRestart { tid: VFS_TID, .. }
            ),
            "exit {n} of {max} is within policy"
        );
    }
    assert!(ops.dead.is_empty() && ops.sent.is_empty() && !service.degraded());

    // One more inside the window: refused, final, and reported exactly once.
    assert!(matches!(
        exit(&mut service, &mut ops, u64::from(max) + 1),
        SupervisorDecision::MarkedDead { tid: VFS_TID, .. }
    ));
    assert_eq!(ops.dead, [VFS_TID]);
    assert!(service.degraded());
    let alert = InitAlert {
        tid: VFS_TID,
        kind: InitAlertKind::ServiceDegraded,
    };
    assert_eq!(
        ops.sent,
        [(ALERT_CAP, SUPERVISOR_OP_INIT_ALERT, alert.encode().to_vec())]
    );
}

#[test]
fn restart_attempts_are_counted_per_window() {
    let (mut service, max) = supervisor();
    let mut ops = Recorder::default();
    for n in 1..=max {
        exit(&mut service, &mut ops, n.into());
    }
    service.advance_ticks(TickDuration(WINDOW + 1));
    assert!(matches!(
        exit(&mut service, &mut ops, 99),
        SupervisorDecision::ScheduledRestart { tid: VFS_TID, .. }
    ));
    assert!(ops.dead.is_empty() && !service.degraded());
}
