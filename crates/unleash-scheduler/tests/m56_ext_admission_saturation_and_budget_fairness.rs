// SPDX-License-Identifier: Apache-2.0
//! Extension M56 — Saturation stricte du pool global `5/50` (`INV-035`),
//! absence de place cachée entre agents/replay/probes et équité multi-projets.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::error::Error;

use unleash_domain::{
    InvocationId, ProjectId, ProviderProbeId, ReplayWorkerId, ReservationId, TimestampMs,
};
use unleash_scheduler::CheckpointEligibility::{Cooperative, SafeBoundary, Unavailable};
use unleash_scheduler::{
    ActiveExecution, AdmissionSnapshot, ControlReserveMode, Decision, ExecutionUnit,
    ProjectFairness, QueuedExecution, SchedulingError, SchedulingSettings, decide,
};

type TestResult = Result<(), Box<dyn Error>>;

const PROJ_A: Option<ProjectId> = Some(ProjectId::from_u128(0xA1));
const PROJ_B: Option<ProjectId> = Some(ProjectId::from_u128(0xB2));
const PROJ_C: Option<ProjectId> = Some(ProjectId::from_u128(0xC3));

fn active_slot(
    id: u128,
    unit: ExecutionUnit,
    project_id: Option<ProjectId>,
    admitted_at: i64,
) -> ActiveExecution {
    ActiveExecution {
        reservation_id: ReservationId::from_u128(id),
        unit,
        project_id,
        admitted_at: TimestampMs::new(admitted_at),
        checkpoint: Unavailable,
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet d'extension vérifiant les plafonds 5 et 50 ainsi que le rejet des bornes invalides"
)]
fn m56_ext_inv035_enforces_exact_5_and_50_ceilings_without_hidden_slot() -> TestResult {
    let projects: BTreeMap<Option<ProjectId>, ProjectFairness> = BTreeMap::new();

    // 1. Default ceiling = 5: 5 mixed active units (2 agents + 2 replay + 1 probe) -> 6th unit MUST wait!
    let five_active = vec![
        active_slot(
            1,
            ExecutionUnit::AgentWork(InvocationId::from_u128(1)),
            PROJ_A,
            10,
        ),
        active_slot(
            2,
            ExecutionUnit::AgentWork(InvocationId::from_u128(2)),
            PROJ_B,
            20,
        ),
        active_slot(
            3,
            ExecutionUnit::ReplayWorker(ReplayWorkerId::from_u128(3)),
            PROJ_A,
            30,
        ),
        active_slot(
            4,
            ExecutionUnit::ReplayWorker(ReplayWorkerId::from_u128(4)),
            PROJ_B,
            40,
        ),
        active_slot(
            5,
            ExecutionUnit::ProviderProbe(ProviderProbeId::from_u128(5)),
            None,
            50,
        ),
    ];
    let sixth_candidates = [
        QueuedExecution {
            unit: ExecutionUnit::AgentWork(InvocationId::from_u128(6)),
            project_id: PROJ_C,
            queued_at: TimestampMs::new(60),
            urgent: true,
        },
        QueuedExecution {
            unit: ExecutionUnit::ReplayWorker(ReplayWorkerId::from_u128(7)),
            project_id: PROJ_C,
            queued_at: TimestampMs::new(61),
            urgent: true,
        },
        QueuedExecution {
            unit: ExecutionUnit::ProviderProbe(ProviderProbeId::from_u128(8)),
            project_id: None,
            queued_at: TimestampMs::new(62),
            urgent: true,
        },
    ];
    let snap_5 = AdmissionSnapshot {
        settings: SchedulingSettings::default(),
        admissions_frozen: false,
        active: &five_active,
        eligible: &sixth_candidates,
        projects: &projects,
        consecutive_controls_with_work: 0,
        checkpoints: &[],
    };
    assert!(
        matches!(decide(&snap_5)?, Decision::Wait { .. }),
        "INV-035: no hidden 6th slot allowed across AgentWork/ReplayWorker/ProviderProbe"
    );

    // 2. Maximum ceiling = 50: 49 active admits exactly the 50th, 50 active blocks the 51st!
    let settings_50 = SchedulingSettings {
        effective_limit: 50,
        control_reserve_mode: ControlReserveMode::Soft,
        control_reserved_units: 1,
        ..SchedulingSettings::default()
    };
    let active_49: Vec<ActiveExecution> = (1_u128..=49)
        .map(|i| {
            let unit = match i % 3 {
                0 => ExecutionUnit::ProviderProbe(ProviderProbeId::from_u128(i)),
                1 => ExecutionUnit::AgentWork(InvocationId::from_u128(i)),
                _ => ExecutionUnit::ReplayWorker(ReplayWorkerId::from_u128(i)),
            };
            active_slot(i, unit, PROJ_A, i64::try_from(i * 10).unwrap_or(0))
        })
        .collect();
    let candidate_50 = [QueuedExecution {
        unit: ExecutionUnit::AgentWork(InvocationId::from_u128(50)),
        project_id: PROJ_B,
        queued_at: TimestampMs::new(500),
        urgent: false,
    }];
    let snap_49 = AdmissionSnapshot {
        settings: settings_50,
        admissions_frozen: false,
        active: &active_49,
        eligible: &candidate_50,
        projects: &projects,
        consecutive_controls_with_work: 0,
        checkpoints: &[],
    };
    assert!(
        matches!(decide(&snap_49)?, Decision::Admit(plan) if plan.unit == candidate_50[0].unit),
        "49 active under ceiling 50 must admit the 50th unit"
    );

    let mut active_50 = active_49;
    active_50.push(active_slot(50, candidate_50[0].unit, PROJ_B, 500));
    let candidate_51 = [QueuedExecution {
        unit: ExecutionUnit::ProviderProbe(ProviderProbeId::from_u128(51)),
        project_id: PROJ_C,
        queued_at: TimestampMs::new(510),
        urgent: true,
    }];
    let snap_50 = AdmissionSnapshot {
        settings: settings_50,
        admissions_frozen: false,
        active: &active_50,
        eligible: &candidate_51,
        projects: &projects,
        consecutive_controls_with_work: 0,
        checkpoints: &[],
    };
    assert!(
        matches!(decide(&snap_50)?, Decision::Wait { .. }),
        "INV-035: 51st unit MUST wait at maximum ceiling 50"
    );

    // 3. Invalid ceilings (0 or 51) MUST be rejected as SchedulingError!
    for bad_limit in [0_u8, 51_u8, 255_u8] {
        let bad_snap = AdmissionSnapshot {
            settings: SchedulingSettings {
                effective_limit: bad_limit,
                ..SchedulingSettings::default()
            },
            admissions_frozen: false,
            active: &[],
            eligible: &candidate_51,
            projects: &projects,
            consecutive_controls_with_work: 0,
            checkpoints: &[],
        };
        assert!(
            matches!(
                decide(&bad_snap),
                Err(SchedulingError::ControlReserveIncoherent)
            ),
            "effective_limit={bad_limit} must be rejected"
        );
    }
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Scénario complet d'extension vérifiant la réserve contrôle dure et l'équité inter-projets"
)]
fn m56_ext_hard_control_reserve_and_project_fairness_prevent_starvation() -> TestResult {
    // Hard reserve: limit=5, reserved=1 -> at most 4 work units, 5th slot reserved strictly for Control!
    let hard_settings = SchedulingSettings {
        effective_limit: 5,
        control_reserve_mode: ControlReserveMode::Hard,
        control_reserved_units: 1,
        ..SchedulingSettings::default()
    };
    let four_work = [
        ActiveExecution {
            reservation_id: ReservationId::from_u128(1),
            unit: ExecutionUnit::AgentWork(InvocationId::from_u128(1)),
            project_id: PROJ_A,
            admitted_at: TimestampMs::new(10),
            checkpoint: Cooperative,
        },
        ActiveExecution {
            reservation_id: ReservationId::from_u128(2),
            unit: ExecutionUnit::AgentWork(InvocationId::from_u128(2)),
            project_id: PROJ_A,
            admitted_at: TimestampMs::new(20),
            checkpoint: SafeBoundary,
        },
        ActiveExecution {
            reservation_id: ReservationId::from_u128(3),
            unit: ExecutionUnit::ReplayWorker(ReplayWorkerId::from_u128(3)),
            project_id: PROJ_A,
            admitted_at: TimestampMs::new(30),
            checkpoint: SafeBoundary,
        },
        ActiveExecution {
            reservation_id: ReservationId::from_u128(4),
            unit: ExecutionUnit::ProviderProbe(ProviderProbeId::from_u128(4)),
            project_id: None,
            admitted_at: TimestampMs::new(40),
            checkpoint: Unavailable,
        },
    ];
    let projects = BTreeMap::from([
        (
            PROJ_A,
            ProjectFairness {
                weight: 1,
                deficit: -3,
            },
        ),
        (
            PROJ_B,
            ProjectFairness {
                weight: 2,
                deficit: 4,
            },
        ),
    ]);

    // 1. Fifth work unit cannot steal the hard control reserve.
    let work_only = [QueuedExecution {
        unit: ExecutionUnit::AgentWork(InvocationId::from_u128(99)),
        project_id: PROJ_B,
        queued_at: TimestampMs::new(50),
        urgent: false,
    }];
    let snap_work = AdmissionSnapshot {
        settings: hard_settings,
        admissions_frozen: false,
        active: &four_work,
        eligible: &work_only,
        projects: &projects,
        consecutive_controls_with_work: 0,
        checkpoints: &[],
    };
    assert!(
        matches!(decide(&snap_work)?, Decision::Wait { .. }),
        "hard control reserve must block 5th work unit"
    );

    // 2. Control unit DOES get admitted immediately into the reserved 5th slot!
    let control_and_work = [
        work_only[0],
        QueuedExecution {
            unit: ExecutionUnit::Control(InvocationId::from_u128(100)),
            project_id: PROJ_B,
            queued_at: TimestampMs::new(55),
            urgent: true,
        },
    ];
    let snap_ctrl = AdmissionSnapshot {
        settings: hard_settings,
        admissions_frozen: false,
        active: &four_work,
        eligible: &control_and_work,
        projects: &projects,
        consecutive_controls_with_work: 0,
        checkpoints: &[],
    };
    assert!(
        matches!(decide(&snap_ctrl)?, Decision::Admit(plan) if plan.unit == control_and_work[1].unit),
        "Control unit must be admitted into hard reserved slot"
    );

    // 3. When a free work slot opens, starved Project B (0 active) wins over busy Project A (3 active).
    let work_both = [
        QueuedExecution {
            unit: ExecutionUnit::AgentWork(InvocationId::from_u128(201)),
            project_id: PROJ_A,
            queued_at: TimestampMs::new(45),
            urgent: false,
        },
        QueuedExecution {
            unit: ExecutionUnit::AgentWork(InvocationId::from_u128(202)),
            project_id: PROJ_B,
            queued_at: TimestampMs::new(50),
            urgent: false,
        },
    ];
    let snap_fair = AdmissionSnapshot {
        settings: SchedulingSettings::default(),
        admissions_frozen: false,
        active: &four_work,
        eligible: &work_both,
        projects: &projects,
        consecutive_controls_with_work: 0,
        checkpoints: &[],
    };
    assert!(
        matches!(decide(&snap_fair)?, Decision::Admit(plan) if plan.unit == work_both[1].unit),
        "project fairness must prioritize starved PROJ_B over busy PROJ_A"
    );
    Ok(())
}
