// SPDX-License-Identifier: Apache-2.0
//! CVE Shield backend tests for `unleash-domain` (`M296 Phase 1`).
//!
//! Covers all domain security invariants, state machines, fence lineage incomparability
//! (`INV-007`), admission slot ownership (`INV-001`), model policy confinement (`INV-018`),
//! anti-retry from `OutcomeUnknown` (`INV-012`), and DSL workflow guard evaluation.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]

use std::str::FromStr as _;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};
use unleash_domain::{
    ActionEvent, ActionOrigin, ActionState, ActorId, AdmissionClass, AgentLevel, AgentState,
    AttemptId, AttemptState, AuthorityGeneration, ClockPort, CommandId, CommittedParallelJoin,
    CompletionPolicy, DaemonEpoch, DaemonMode, DaemonStartupIssue, DataLocality,
    DomainTransitionError, Fence, FenceError, GoalState, GuardMode, GuardTruth, IdGeneratorPort,
    InvocationId, InvocationState, LineageFence, LineageToken, MicrosAmount, MissionState,
    ModelPolicy, PublicationState, ReconcileOutcome, ReconcileStrategy, RecoveryClassification,
    ReplayWorkerId, Revision, SecretRef, Sequence, Sha256Digest, StopOutcome, StoppedForEachLoop,
    TimestampMs, WaitReason, evaluate_workflow_guard_json, transition_action,
    transition_agent_state, transition_attempt, transition_daemon_mode, transition_goal_state,
    transition_invocation_state, transition_mission_state, transition_publication_state,
};
use uuid::Uuid;

struct FixedClock(TimestampMs);
impl ClockPort for FixedClock {
    fn now_ms(&self) -> TimestampMs {
        self.0
    }
}

struct SeqIdGen(AtomicU64);
impl IdGeneratorPort for SeqIdGen {
    fn new_uuid(&self) -> Uuid {
        let next = self.0.fetch_add(1, Ordering::Relaxed);
        Uuid::from_u128(u128::from(next))
    }
}

#[test]
fn cve_shield_policy_goal_mission_agent_and_daemon_state_machines() {
    // ModelPolicy / DataLocality Display & serde
    assert_eq!(ModelPolicy::Forbidden.to_string(), "forbidden");
    assert_eq!(ModelPolicy::AllowedBounded.to_string(), "allowed_bounded");
    assert_eq!(DataLocality::LocalOnly.to_string(), "local_only");
    assert_eq!(DataLocality::ApprovedRemote.to_string(), "approved_remote");

    // PublicationState transitions & predicates
    for (st, expected, usable, revoked) in [
        (PublicationState::Draft, "draft", false, false),
        (PublicationState::Validated, "validated", false, false),
        (PublicationState::Published, "published", true, false),
        (PublicationState::Deprecated, "deprecated", false, false),
        (PublicationState::Revoked, "revoked", false, true),
    ] {
        assert_eq!(st.to_string(), expected);
        assert_eq!(st.is_usable_for_new_runs(), usable);
        assert_eq!(st.is_revoked(), revoked);
    }
    assert_eq!(
        transition_publication_state(PublicationState::Draft, PublicationState::Draft),
        Ok(PublicationState::Draft)
    );
    assert_eq!(
        transition_publication_state(PublicationState::Draft, PublicationState::Validated),
        Ok(PublicationState::Validated)
    );
    assert_eq!(
        transition_publication_state(PublicationState::Validated, PublicationState::Draft),
        Ok(PublicationState::Draft)
    );
    assert_eq!(
        transition_publication_state(PublicationState::Validated, PublicationState::Published),
        Ok(PublicationState::Published)
    );
    assert_eq!(
        transition_publication_state(PublicationState::Published, PublicationState::Deprecated),
        Ok(PublicationState::Deprecated)
    );
    assert_eq!(
        transition_publication_state(PublicationState::Published, PublicationState::Revoked),
        Ok(PublicationState::Revoked)
    );
    assert_eq!(
        transition_publication_state(PublicationState::Deprecated, PublicationState::Revoked),
        Ok(PublicationState::Revoked)
    );
    assert!(matches!(
        transition_publication_state(PublicationState::Revoked, PublicationState::Published),
        Err(DomainTransitionError::InvalidTransition { .. })
    ));
    assert!(matches!(
        transition_publication_state(PublicationState::Draft, PublicationState::Published),
        Err(DomainTransitionError::InvalidTransition { .. })
    ));

    // CompletionPolicy INV-018: OwnerAgent strictly forbidden under ModelPolicy::Forbidden
    assert_eq!(CompletionPolicy::Mechanical.to_string(), "mechanical");
    assert_eq!(CompletionPolicy::Human.to_string(), "human");
    assert_eq!(CompletionPolicy::OwnerAgent.to_string(), "owner_agent");
    assert!(
        CompletionPolicy::Mechanical
            .validate_with_model_policy(ModelPolicy::Forbidden)
            .is_ok()
    );
    assert!(
        CompletionPolicy::Human
            .validate_with_model_policy(ModelPolicy::Forbidden)
            .is_ok()
    );
    assert!(
        CompletionPolicy::OwnerAgent
            .validate_with_model_policy(ModelPolicy::AllowedBounded)
            .is_ok()
    );
    assert!(matches!(
        CompletionPolicy::OwnerAgent.validate_with_model_policy(ModelPolicy::Forbidden),
        Err(DomainTransitionError::PolicyViolation { .. })
    ));

    // GoalState transitions & immutability
    for (st, txt, term) in [
        (GoalState::Draft, "draft", false),
        (GoalState::Active, "active", false),
        (GoalState::Blocked, "blocked", false),
        (GoalState::Achieved, "achieved", true),
        (GoalState::Cancelled, "cancelled", true),
    ] {
        assert_eq!(st.to_string(), txt);
        assert_eq!(st.is_terminal(), term);
    }
    assert_eq!(
        transition_goal_state(GoalState::Draft, GoalState::Active),
        Ok(GoalState::Active)
    );
    assert_eq!(
        transition_goal_state(GoalState::Active, GoalState::Blocked),
        Ok(GoalState::Blocked)
    );
    assert_eq!(
        transition_goal_state(GoalState::Blocked, GoalState::Active),
        Ok(GoalState::Active)
    );
    assert_eq!(
        transition_goal_state(GoalState::Active, GoalState::Achieved),
        Ok(GoalState::Achieved)
    );
    assert_eq!(
        transition_goal_state(GoalState::Draft, GoalState::Cancelled),
        Ok(GoalState::Cancelled)
    );
    assert!(matches!(
        transition_goal_state(GoalState::Draft, GoalState::Achieved),
        Err(DomainTransitionError::InvalidTransition { .. })
    ));
    assert!(matches!(
        transition_goal_state(GoalState::Achieved, GoalState::Active),
        Err(DomainTransitionError::TerminalImmutable { .. })
    ));
    assert!(matches!(
        transition_goal_state(GoalState::Cancelled, GoalState::Active),
        Err(DomainTransitionError::TerminalImmutable { .. })
    ));

    // MissionState transitions & immutability
    for (st, txt, term) in [
        (MissionState::Proposed, "proposed", false),
        (MissionState::Ready, "ready", false),
        (MissionState::Active, "active", false),
        (MissionState::Paused, "paused", false),
        (MissionState::Blocked, "blocked", false),
        (MissionState::Succeeded, "succeeded", true),
        (MissionState::Failed, "failed", true),
        (MissionState::Cancelled, "cancelled", true),
    ] {
        assert_eq!(st.to_string(), txt);
        assert_eq!(st.is_terminal(), term);
    }
    assert_eq!(
        transition_mission_state(MissionState::Proposed, MissionState::Ready),
        Ok(MissionState::Ready)
    );
    assert_eq!(
        transition_mission_state(MissionState::Ready, MissionState::Active),
        Ok(MissionState::Active)
    );
    assert_eq!(
        transition_mission_state(MissionState::Active, MissionState::Paused),
        Ok(MissionState::Paused)
    );
    assert_eq!(
        transition_mission_state(MissionState::Paused, MissionState::Active),
        Ok(MissionState::Active)
    );
    assert_eq!(
        transition_mission_state(MissionState::Active, MissionState::Blocked),
        Ok(MissionState::Blocked)
    );
    assert_eq!(
        transition_mission_state(MissionState::Blocked, MissionState::Failed),
        Ok(MissionState::Failed)
    );
    assert_eq!(
        transition_mission_state(MissionState::Active, MissionState::Succeeded),
        Ok(MissionState::Succeeded)
    );
    assert!(matches!(
        transition_mission_state(MissionState::Proposed, MissionState::Succeeded),
        Err(DomainTransitionError::InvalidTransition { .. })
    ));
    assert!(matches!(
        transition_mission_state(MissionState::Succeeded, MissionState::Active),
        Err(DomainTransitionError::TerminalImmutable { .. })
    ));

    // AgentLevel & AgentState
    assert_eq!(AgentLevel::N.to_string(), "N");
    assert_eq!(AgentLevel::NPlus1.to_string(), "N+1");
    assert_eq!(AgentLevel::NPlus2.to_string(), "N+2");
    assert!(AgentLevel::N < AgentLevel::NPlus1 && AgentLevel::NPlus1 < AgentLevel::NPlus2);
    for (st, txt, retired) in [
        (AgentState::Dormant, "dormant", false),
        (AgentState::Eligible, "eligible", false),
        (AgentState::Active, "active", false),
        (AgentState::Blocked, "blocked", false),
        (AgentState::Paused, "paused", false),
        (AgentState::Retired, "retired", true),
    ] {
        assert_eq!(st.to_string(), txt);
        assert_eq!(st.is_retired(), retired);
    }
    assert_eq!(
        transition_agent_state(AgentState::Dormant, AgentState::Eligible),
        Ok(AgentState::Eligible)
    );
    assert_eq!(
        transition_agent_state(AgentState::Eligible, AgentState::Active),
        Ok(AgentState::Active)
    );
    assert_eq!(
        transition_agent_state(AgentState::Active, AgentState::Blocked),
        Ok(AgentState::Blocked)
    );
    assert_eq!(
        transition_agent_state(AgentState::Blocked, AgentState::Dormant),
        Ok(AgentState::Dormant)
    );
    assert_eq!(
        transition_agent_state(AgentState::Active, AgentState::Paused),
        Ok(AgentState::Paused)
    );
    assert_eq!(
        transition_agent_state(AgentState::Paused, AgentState::Retired),
        Ok(AgentState::Retired)
    );
    assert!(matches!(
        transition_agent_state(AgentState::Dormant, AgentState::Paused),
        Err(DomainTransitionError::InvalidTransition { .. })
    ));
    assert!(matches!(
        transition_agent_state(AgentState::Retired, AgentState::Active),
        Err(DomainTransitionError::TerminalImmutable { .. })
    ));

    // DaemonMode / DaemonStartupIssue / StopOutcome
    for (mode, txt) in [
        (DaemonMode::Starting, "starting"),
        (DaemonMode::Recovering, "recovering"),
        (DaemonMode::Ready, "ready"),
        (DaemonMode::Degraded, "degraded"),
        (DaemonMode::ReadOnlyRecovery, "read_only_recovery"),
        (DaemonMode::Draining, "draining"),
        (DaemonMode::Stopped, "stopped"),
    ] {
        assert_eq!(mode.to_string(), txt);
    }
    assert_eq!(
        DaemonStartupIssue::AlreadyRunning.to_string(),
        "already_running"
    );
    assert_eq!(
        DaemonStartupIssue::AuthorityAlreadyActive.to_string(),
        "AuthorityAlreadyActive"
    );
    assert_eq!(DaemonStartupIssue::FailedStart.to_string(), "failed_start");
    assert_eq!(StopOutcome::Complete.to_string(), "complete");
    assert_eq!(StopOutcome::Partial.to_string(), "partial");
    assert_eq!(StopOutcome::Unknown.to_string(), "unknown");
    assert_eq!(
        transition_daemon_mode(DaemonMode::Starting, DaemonMode::Recovering),
        Ok(DaemonMode::Recovering)
    );
    assert_eq!(
        transition_daemon_mode(DaemonMode::Recovering, DaemonMode::Ready),
        Ok(DaemonMode::Ready)
    );
    assert_eq!(
        transition_daemon_mode(DaemonMode::Ready, DaemonMode::Degraded),
        Ok(DaemonMode::Degraded)
    );
    assert_eq!(
        transition_daemon_mode(DaemonMode::Degraded, DaemonMode::ReadOnlyRecovery),
        Ok(DaemonMode::ReadOnlyRecovery)
    );
    assert_eq!(
        transition_daemon_mode(DaemonMode::ReadOnlyRecovery, DaemonMode::Draining),
        Ok(DaemonMode::Draining)
    );
    assert_eq!(
        transition_daemon_mode(DaemonMode::Draining, DaemonMode::Stopped),
        Ok(DaemonMode::Stopped)
    );
    assert_eq!(
        transition_daemon_mode(DaemonMode::Stopped, DaemonMode::Starting),
        Ok(DaemonMode::Starting)
    );
    assert!(matches!(
        transition_daemon_mode(DaemonMode::Starting, DaemonMode::Ready),
        Err(DomainTransitionError::InvalidTransition { .. })
    ));
}

#[test]
fn cve_shield_invocation_attempt_and_action_state_machines() {
    // WaitReason & AdmissionClass
    for (r, txt) in [
        (WaitReason::WaitingOwner, "waiting_owner"),
        (WaitReason::WaitingChildren, "waiting_children"),
        (WaitReason::Authentication, "authentication"),
        (WaitReason::DocumentEvent, "document_event"),
        (WaitReason::Budget, "budget"),
        (WaitReason::Timer, "timer"),
    ] {
        assert_eq!(r.to_string(), txt);
    }
    assert_eq!(AdmissionClass::Control.to_string(), "control");
    assert_eq!(AdmissionClass::Work.to_string(), "work");

    // InvocationState slot ownership (INV-001) and transitions
    for (st, txt, term, slot_if_not_neutralized, slot_if_neutralized) in [
        (InvocationState::Queued, "queued", false, false, false),
        (InvocationState::Admitted, "admitted", false, true, true),
        (InvocationState::Running, "running", false, true, true),
        (
            InvocationState::Checkpointing,
            "checkpointing",
            false,
            true,
            true,
        ),
        (
            InvocationState::WaitingDurable,
            "waiting_durable",
            false,
            false,
            false,
        ),
        (
            InvocationState::Reconciling,
            "reconciling",
            false,
            true,
            false,
        ),
        (InvocationState::Completed, "completed", true, false, false),
        (InvocationState::Failed, "failed", true, false, false),
        (InvocationState::Cancelled, "cancelled", true, false, false),
    ] {
        assert_eq!(st.to_string(), txt);
        assert_eq!(st.is_terminal(), term);
        assert_eq!(st.owns_slot(false), slot_if_not_neutralized);
        assert_eq!(st.owns_slot(true), slot_if_neutralized);
    }
    assert_eq!(
        transition_invocation_state(InvocationState::Queued, InvocationState::Admitted),
        Ok(InvocationState::Admitted)
    );
    assert_eq!(
        transition_invocation_state(InvocationState::Admitted, InvocationState::Running),
        Ok(InvocationState::Running)
    );
    assert_eq!(
        transition_invocation_state(InvocationState::Running, InvocationState::Checkpointing),
        Ok(InvocationState::Checkpointing)
    );
    assert_eq!(
        transition_invocation_state(
            InvocationState::Checkpointing,
            InvocationState::WaitingDurable
        ),
        Ok(InvocationState::WaitingDurable)
    );
    assert_eq!(
        transition_invocation_state(InvocationState::WaitingDurable, InvocationState::Queued),
        Ok(InvocationState::Queued)
    );
    assert_eq!(
        transition_invocation_state(InvocationState::Admitted, InvocationState::Reconciling),
        Ok(InvocationState::Reconciling)
    );
    assert_eq!(
        transition_invocation_state(InvocationState::Reconciling, InvocationState::Failed),
        Ok(InvocationState::Failed)
    );
    assert!(matches!(
        transition_invocation_state(InvocationState::Queued, InvocationState::Completed),
        Err(DomainTransitionError::InvalidTransition { .. })
    ));
    assert!(matches!(
        transition_invocation_state(InvocationState::Completed, InvocationState::Running),
        Err(DomainTransitionError::TerminalImmutable { .. })
    ));

    // AttemptState irreversibility
    for (st, txt, active, term) in [
        (AttemptState::Admitted, "admitted", true, false),
        (AttemptState::Running, "running", true, false),
        (AttemptState::Checkpointing, "checkpointing", true, false),
        (AttemptState::Reconciling, "reconciling", true, false),
        (AttemptState::Ended, "ended", false, true),
        (AttemptState::Failed, "failed", false, true),
        (AttemptState::Fenced, "fenced", false, true),
    ] {
        assert_eq!(st.to_string(), txt);
        assert_eq!(st.is_active(), active);
        assert_eq!(st.is_terminal(), term);
    }
    assert_eq!(
        transition_attempt(AttemptState::Admitted, AttemptState::Running),
        Ok(AttemptState::Running)
    );
    assert_eq!(
        transition_attempt(AttemptState::Running, AttemptState::Reconciling),
        Ok(AttemptState::Reconciling)
    );
    assert_eq!(
        transition_attempt(AttemptState::Reconciling, AttemptState::Fenced),
        Ok(AttemptState::Fenced)
    );
    assert!(matches!(
        transition_attempt(AttemptState::Admitted, AttemptState::Ended),
        Err(DomainTransitionError::InvalidTransition { .. })
    ));
    assert!(matches!(
        transition_attempt(AttemptState::Ended, AttemptState::Running),
        Err(DomainTransitionError::AttemptIrreversible { .. })
    ));
    assert!(matches!(
        transition_attempt(AttemptState::Fenced, AttemptState::Running),
        Err(DomainTransitionError::AttemptIrreversible { .. })
    ));

    // ActionState, ReconcileStrategy, ReconcileOutcome, RecoveryClassification, ActionOrigin
    for (st, txt) in [
        (ActionState::Prepared, "prepared"),
        (ActionState::Authorizing, "authorizing"),
        (ActionState::ApprovalRequired, "approval_required"),
        (ActionState::Authorized, "authorized"),
        (ActionState::Denied, "denied"),
        (ActionState::Dispatching, "dispatching"),
        (ActionState::InFlight, "in_flight"),
        (ActionState::ObservedSuccess, "observed_success"),
        (ActionState::ObservedFailure, "observed_failure"),
        (ActionState::OutcomeUnknown, "outcome_unknown"),
        (ActionState::CancelRequested, "cancel_requested"),
        (ActionState::Cancelled, "cancelled"),
    ] {
        assert_eq!(st.to_string(), txt);
    }
    for (s, txt) in [
        (ReconcileStrategy::ReadOnlyRetryable, "read_only_retryable"),
        (
            ReconcileStrategy::LocalCompareAndSet,
            "local_compare_and_set",
        ),
        (
            ReconcileStrategy::ProviderIdempotency,
            "provider_idempotency",
        ),
        (ReconcileStrategy::ObserveThenDecide, "observe_then_decide"),
        (
            ReconcileStrategy::ManualReconciliation,
            "manual_reconciliation",
        ),
    ] {
        assert_eq!(s.to_string(), txt);
    }
    for (o, txt) in [
        (ReconcileOutcome::ConfirmedSuccess, "confirmed_success"),
        (
            ReconcileOutcome::ConfirmedFailureNoEffect,
            "confirmed_failure_no_effect",
        ),
        (ReconcileOutcome::StillRunning, "still_running"),
        (ReconcileOutcome::Conflict, "conflict"),
        (ReconcileOutcome::Unknown, "unknown"),
    ] {
        assert_eq!(o.to_string(), txt);
    }
    for (c, txt) in [
        (RecoveryClassification::NotDispatched, "not_dispatched"),
        (RecoveryClassification::InFlight, "in_flight"),
        (
            RecoveryClassification::ConfirmedSuccess,
            "confirmed_success",
        ),
        (
            RecoveryClassification::ConfirmedFailureNoEffect,
            "confirmed_failure_no_effect",
        ),
        (RecoveryClassification::Conflict, "conflict"),
        (RecoveryClassification::Unknown, "unknown"),
    ] {
        assert_eq!(c.to_string(), txt);
    }
    let _origins = [
        ActionOrigin::Invocation {
            invocation_id: InvocationId::from_u128(1),
            attempt_id: AttemptId::from_u128(2),
        },
        ActionOrigin::Replay {
            replay_worker_id: ReplayWorkerId::from_u128(3),
        },
        ActionOrigin::ControlPlane {
            control_principal_id: ActorId::new("control:root").expect("actor"),
        },
    ];

    // GuardRequired fail-closed & GuardOptional fallback
    assert_eq!(
        transition_action(
            ActionState::Authorizing,
            ActionEvent::GuardUnavailable {
                mode: GuardMode::GuardRequired,
                fallback_decision: Some(true),
            },
        ),
        Err(DomainTransitionError::GuardUnavailableFailClosed)
    );
    assert_eq!(
        transition_action(
            ActionState::Authorizing,
            ActionEvent::GuardUnavailable {
                mode: GuardMode::GuardOptional,
                fallback_decision: Some(true),
            },
        ),
        Ok(ActionState::Authorized)
    );
    assert_eq!(
        transition_action(
            ActionState::Authorizing,
            ActionEvent::GuardUnavailable {
                mode: GuardMode::GuardOptional,
                fallback_decision: Some(false),
            },
        ),
        Ok(ActionState::Denied)
    );
    assert_eq!(
        transition_action(
            ActionState::Authorizing,
            ActionEvent::GuardUnavailable {
                mode: GuardMode::GuardOptional,
                fallback_decision: None,
            },
        ),
        Err(DomainTransitionError::GuardUnavailableFailClosed)
    );
    assert_eq!(
        transition_action(
            ActionState::ApprovalRequired,
            ActionEvent::HumanApprovalDecision { approved: true },
        ),
        Ok(ActionState::Authorized)
    );
    assert_eq!(
        transition_action(
            ActionState::ApprovalRequired,
            ActionEvent::HumanApprovalDecision { approved: false },
        ),
        Ok(ActionState::Denied)
    );
    assert_eq!(
        transition_action(
            ActionState::Authorized,
            ActionEvent::ReevaluateAuthorized { revoked: true },
        ),
        Ok(ActionState::Denied)
    );
    assert_eq!(
        transition_action(
            ActionState::Authorized,
            ActionEvent::ReevaluateAuthorized { revoked: false },
        ),
        Ok(ActionState::Authorizing)
    );
    // CancelRequested reconciliation matrix
    assert_eq!(
        transition_action(
            ActionState::CancelRequested,
            ActionEvent::ApplyReconciliation(ReconcileOutcome::ConfirmedSuccess),
        ),
        Ok(ActionState::ObservedSuccess)
    );
    assert_eq!(
        transition_action(
            ActionState::CancelRequested,
            ActionEvent::ApplyReconciliation(ReconcileOutcome::ConfirmedFailureNoEffect),
        ),
        Ok(ActionState::Cancelled)
    );
    assert_eq!(
        transition_action(
            ActionState::CancelRequested,
            ActionEvent::ApplyReconciliation(ReconcileOutcome::StillRunning),
        ),
        Ok(ActionState::CancelRequested)
    );
    assert_eq!(
        transition_action(
            ActionState::CancelRequested,
            ActionEvent::ApplyReconciliation(ReconcileOutcome::Conflict),
        ),
        Ok(ActionState::OutcomeUnknown)
    );
    // INV-012: Cannot retry from OutcomeUnknown
    assert_eq!(
        transition_action(
            ActionState::OutcomeUnknown,
            ActionEvent::CommitDispatchMarker,
        ),
        Err(DomainTransitionError::CannotRetryOutcomeUnknown)
    );
    assert_eq!(
        transition_action(
            ActionState::OutcomeUnknown,
            ActionEvent::RetryAfterObservedFailure {
                strategy_allows_retry: true,
                authorization_still_valid: true,
            },
        ),
        Err(DomainTransitionError::CannotRetryOutcomeUnknown)
    );
    // ObservedFailure retry policy branches
    assert!(matches!(
        transition_action(
            ActionState::ObservedFailure,
            ActionEvent::RetryAfterObservedFailure {
                strategy_allows_retry: false,
                authorization_still_valid: true,
            },
        ),
        Err(DomainTransitionError::InvalidTransition { .. })
    ));
    assert_eq!(
        transition_action(
            ActionState::ObservedFailure,
            ActionEvent::RetryAfterObservedFailure {
                strategy_allows_retry: true,
                authorization_still_valid: true,
            },
        ),
        Ok(ActionState::Dispatching)
    );
    assert_eq!(
        transition_action(
            ActionState::ObservedFailure,
            ActionEvent::RetryAfterObservedFailure {
                strategy_allows_retry: true,
                authorization_still_valid: false,
            },
        ),
        Ok(ActionState::Authorizing)
    );
    assert!(matches!(
        transition_action(ActionState::ObservedSuccess, ActionEvent::CancelAction),
        Err(DomainTransitionError::TerminalImmutable { .. })
    ));
}

#[test]
fn cve_shield_workflow_guard_fences_ports_and_ids() {
    let mut inputs = Map::new();
    inputs.insert("env".into(), json!("prod"));
    inputs.insert("retries".into(), json!(3));
    inputs.insert("enabled".into(), json!(true));
    inputs.insert("empty".into(), Value::Null);
    inputs.insert("nested".into(), json!({ "a~b": { "c/d": 42 } }));
    let mut facts = Map::new();
    facts.insert("approved".into(), json!(true));
    let mut results = Map::new();
    results.insert("step1".into(), json!({ "status": "ok", "count": 10 }));
    let top_items = vec![json!({ "id": "row-0" }), json!({ "id": "row-1" })];

    // exists across input, facts, results, rows, unknown
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "exists", "path": "/input/env"}),
            Some(&inputs),
            Some(&facts),
            Some(&results),
            Some(&top_items),
        ),
        Ok(GuardTruth::True)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "exists", "path": "/input/missing"}),
            Some(&inputs),
            None,
            None,
            None,
        ),
        Ok(GuardTruth::False)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "exists", "path": "/input/missing"}),
            None,
            None,
            None,
            None,
        ),
        Ok(GuardTruth::Unknown)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "exists", "path": "/input"}),
            Some(&inputs),
            None,
            None,
            None,
        ),
        Ok(GuardTruth::True)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "exists", "path": "/input/rows"}),
            Some(&inputs),
            None,
            None,
            Some(&top_items),
        ),
        Ok(GuardTruth::True)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "eq", "path": "/input/rows/1/id", "value": "row-1"}),
            Some(&inputs),
            None,
            None,
            Some(&top_items),
        ),
        Ok(GuardTruth::True)
    );
    // RFC 6901 pointer unescaping (~0 -> ~, ~1 -> /)
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "eq", "path": "/input/nested/a~0b/c~1d", "value": 42}),
            Some(&inputs),
            None,
            None,
            None,
        ),
        Ok(GuardTruth::True)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "exists", "path": "/facts"}),
            None,
            Some(&facts),
            None,
            None,
        ),
        Ok(GuardTruth::True)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "exists", "path": "/facts/missing"}),
            None,
            Some(&facts),
            None,
            None,
        ),
        Ok(GuardTruth::Unknown)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "exists", "path": "/results"}),
            None,
            None,
            Some(&results),
            None,
        ),
        Ok(GuardTruth::False)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "exists", "path": "/results/step1"}),
            None,
            None,
            Some(&results),
            None,
        ),
        Ok(GuardTruth::True)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "exists", "path": "/results/unknown_step"}),
            None,
            None,
            Some(&results),
            None,
        ),
        Ok(GuardTruth::False)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "exists", "path": "/unknown_root/x"}),
            Some(&inputs),
            Some(&facts),
            Some(&results),
            None,
        ),
        Ok(GuardTruth::False)
    );

    // Logical ops: all, any, not (three-valued Kleene logic)
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({
                "op": "all",
                "terms": [
                    {"op": "eq", "path": "/input/enabled", "value": true},
                    {"op": "ne", "path": "/input/env", "value": "dev"},
                    {"op": "eq", "path": "/input/empty", "value": null},
                    {"op": "in", "path": "/results/step1/status", "values": ["ok", "done"]},
                    {"op": "lt", "path": "/input/retries", "value": 5},
                    {"op": "lte", "path": "/input/retries", "value": 3},
                    {"op": "gt", "path": "/results/step1/count", "value": 5},
                    {"op": "gte", "path": "/results/step1/count", "value": 10},
                    {"op": "not", "term": {"op": "eq", "path": "/input/env", "value": "staging"}}
                ]
            }),
            Some(&inputs),
            Some(&facts),
            Some(&results),
            None,
        ),
        Ok(GuardTruth::True)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({
                "op": "any",
                "terms": [
                    {"op": "eq", "path": "/facts/not_yet", "value": true},
                    {"op": "eq", "path": "/input/env", "value": "prod"}
                ]
            }),
            Some(&inputs),
            Some(&facts),
            None,
            None,
        ),
        Ok(GuardTruth::True)
    );
    assert_eq!(
        evaluate_workflow_guard_json(
            &json!({"op": "not", "term": {"op": "eq", "path": "/facts/not_yet", "value": true}}),
            None,
            Some(&facts),
            None,
            None,
        ),
        Ok(GuardTruth::Unknown)
    );

    // Hostile / malformed guards MUST fail closed with Err
    for bad_guard in [
        json!("not-an-object"),
        json!({}),
        json!({"op": "eval_shell", "path": "/input/env"}),
        json!({"op": "exists"}),
        json!({"op": "all"}),
        json!({"op": "not"}),
        json!({"op": "eq", "path": "/input/env"}),
        json!({"op": "ne", "path": "/input/env"}),
        json!({"op": "in", "path": "/input/env"}),
        json!({"op": "lt", "path": "/input/retries", "value": 9_007_199_254_740_992_i64}),
        json!({"op": "eq", "path": "/input/env", "value": [1, 2]}),
        json!({"op": "lt", "path": "/input/env", "value": 5}),
    ] {
        assert!(
            evaluate_workflow_guard_json(&bad_guard, Some(&inputs), None, None, None).is_err(),
            "hostile guard must fail closed: {bad_guard}"
        );
    }

    // CommittedParallelJoin & StoppedForEachLoop strict serde (deny_unknown_fields)
    let join = CommittedParallelJoin {
        join_activation_key: "p1@root".into(),
        node_id: "p1".into(),
        iteration_vector: vec![0],
        winning_branches: vec!["b1".into()],
        visited_loops: vec!["l1".into()],
        stopped_loops: vec![StoppedForEachLoop {
            loop_id: "l2".into(),
            parallel_node_id: "p1".into(),
            branch_id: "b2".into(),
            reason: "loser_stopped".into(),
        }],
        output: json!({"status": "succeeded"}),
    };
    let encoded = serde_json::to_string(&join).expect("serialize join");
    let decoded: CommittedParallelJoin = serde_json::from_str(&encoded).expect("deserialize join");
    assert_eq!(decoded, join);
    assert!(
        serde_json::from_str::<StoppedForEachLoop>(
            r#"{"loop_id":"l","parallel_node_id":"p","branch_id":"b","reason":"r","extra":1}"#
        )
        .is_err()
    );

    // Fences, LineageFence (INV-007 incomparability across generations), MicrosAmount, Ports, IDs
    let g1 = AuthorityGeneration::from_u128(0x1111);
    let g2 = AuthorityGeneration::from_u128(0x2222);
    assert_eq!(LineageToken::new(g1).generation(), g1);
    let f1 = LineageFence::new(g1, DaemonEpoch::INITIAL, Fence::ZERO.next());
    let f2 = LineageFence::new(g1, DaemonEpoch::INITIAL, Fence::new(2));
    let f3 = LineageFence::new(g1, DaemonEpoch::INITIAL.next(), Fence::ZERO);
    let f_other = LineageFence::new(g2, DaemonEpoch::new(99), Fence::new(99));
    assert!(f1 < f2 && f2 < f3);
    assert!(f1.partial_cmp(&f_other).is_none());
    assert!(f1.check_monotone_successor(&f2).is_ok());
    assert!(f1.check_monotone_successor(&f3).is_ok());
    assert!(matches!(
        f2.check_monotone_successor(&f1),
        Err(FenceError::StaleFence { .. })
    ));
    assert!(matches!(
        f1.check_monotone_successor(&f_other),
        Err(FenceError::LineageMismatch { .. })
    ));

    assert_eq!(Revision::INITIAL.next().to_string(), "1");
    assert_eq!(DaemonEpoch::INITIAL.next().to_string(), "2");
    assert_eq!(Fence::ZERO.next().to_string(), "1");
    assert_eq!(Sequence::INITIAL.next().to_string(), "2");
    let ts = TimestampMs::new(1_700_000_000_000);
    assert_eq!(ts.as_i64(), 1_700_000_000_000);
    assert_eq!(ts.to_string(), "1700000000000ms");
    let m1 = MicrosAmount::new(100);
    let m2 = MicrosAmount::new(40);
    assert_eq!(m1.saturating_add(m2).as_u64(), 140);
    assert_eq!(m1.checked_sub(m2), Some(MicrosAmount::new(60)));
    assert_eq!(m2.checked_sub(m1), None);
    assert_eq!(m1.to_string(), "100µ");

    let clock = FixedClock(ts);
    assert_eq!(clock.now_ms(), ts);
    let id_gen = SeqIdGen(AtomicU64::new(100));
    let _ = (
        id_gen.new_command_id(),
        id_gen.new_run_id(),
        id_gen.new_step_id(),
        id_gen.new_task_id(),
        id_gen.new_agent_id(),
        id_gen.new_session_id(),
        id_gen.new_invocation_id(),
        id_gen.new_action_id(),
    );

    let cmd = CommandId::from_str("00000000-0000-0000-0000-000000000042").expect("parse uuid");
    assert_eq!(Uuid::from(cmd), cmd.as_uuid());
    assert!(CommandId::try_from("not-a-uuid").is_err());
    assert!(AuthorityGeneration::from_str("not-a-uuid").is_err());
    let sha = Sha256Digest::from_bytes(b"unleash-cve-shield");
    assert!(sha.to_string().starts_with("sha256:"));
    assert_eq!(sha.to_string().len(), 71);
    assert!(SecretRef::new("provider/openai/api-key").is_ok());
    assert!(SecretRef::new("").is_err());
}
