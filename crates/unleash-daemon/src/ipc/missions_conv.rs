// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les objectifs (`Goal`), missions, agents, conversations,
//! décisions et le démarrage guidé (`guided setup`).

use std::collections::HashSet;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::OwnedSemaphorePermit;
use unleash_domain::{
    ActionId, AgentId, AgentLevel, AgentState, CommandId, CompletionPolicy, DaemonMode, DraftId,
    GoalId, GoalState, InvocationId, InvocationState, MissionId, MissionState, ModelPolicy,
    ProjectId, ReceiptId, Revision, RunId, Sequence, Sha256Digest, StepId, StreamId, TaskId,
    WaitReason,
};
use unleash_harness::orchestration::{
    closure as orch_closure, decision as orch_decision, hierarchy as orch_hierarchy,
};
use unleash_protocol::dto::{
    AgentSummaryItem, ApplyGuidedSetupPayload, ConnectorAccessMode, ConnectorAssignmentProjection,
    ConnectorOwnerType, ConversationDetailResponse, ConversationMessageProjection,
    ConversationSummaryItem, CreateGoalPayload, CreateGuidedSetupDraftPayload, DecisionProjection,
    DependencyProjection, DependencyState, DiagnosticItem, DiagnosticSeverity,
    GetConversationQuery, GetDecisionQuery, GetDependencyQuery, GetGoalQuery,
    GetGuidedSetupDraftQuery, GetGuidedSetupValidationQuery, GetInvocationManifestQuery,
    GetMessageQuery, GetMissionQuery, GetSetupPreviewQuery, GoalProjection,
    GuidedSetupDraftProjection, GuidedSetupValidationProjection, GuidedSetupValidationStatus,
    GuidedTemplateProjection, InterruptionTargetKind, InvocationListItem,
    InvocationManifestProjection, ListAgentsQuery, ListAgentsResponse, ListAssignmentsQuery,
    ListAssignmentsResponse, ListConversationsQuery, ListConversationsResponse, ListDecisionsQuery,
    ListDecisionsResponse, ListDependenciesQuery, ListDependenciesResponse, ListGoalsQuery,
    ListGoalsResponse, ListGuidedTemplatesQuery, ListGuidedTemplatesResponse, ListInvocationsQuery,
    ListInvocationsResponse, ListMissionsQuery, ListMissionsResponse, MessageAudience,
    MissionProjection, OwnerKind, ReassignmentDrainPolicy, RecordGoalDecisionPayload,
    RecordMissionDecisionPayload, RequestAgentReassignmentPayload, RequestCorrectionPayload,
    RequestDependencyPayload, RequestInterruptionPayload, ReviseGoalPayload, ReviseMissionPayload,
    RevisionPolicy, SaveGuidedSetupDraftPayload, ScopeKind, SearchConversationsQuery,
    SearchConversationsResponse, SendHumanMessagePayload, SetupPreviewProjection, TypedRef,
    ValidateGuidedSetupPayload,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCausationKind, EventCursor, IpcError,
    QueryEnvelope, QueryResponse, ReasonCode, ReceiptState, RetryClass, Sensitivity,
    compute_command_digest_v2,
};
use unleash_store::connectors::{
    ConnectorAccessMode as StoreConnectorAccessMode,
    ConnectorAssignmentRecord as StoreConnectorAssignmentRecord,
    ConnectorAssignmentState as StoreConnectorAssignmentState,
    ConnectorOwnerType as StoreConnectorOwnerType,
    ConnectorRevisionPolicy as StoreConnectorRevisionPolicy,
    ConnectorTargetKind as StoreConnectorTargetKind,
    ListAssignmentsQuery as StoreListAssignmentsQuery,
};
use unleash_store::conversations::{
    AgentSummaryRecord, CompletionPolicy as StoreCompletionPolicy, ConversationDetail,
    ConversationMessageRecord, ConversationRecord, ConversationSubjectKind,
    GetConversationQuery as StoreGetConversationQuery, GoalRecord, InterruptionTarget,
    ListAgentsQuery as StoreListAgentsQuery, ListConversationsQuery as StoreListConversationsQuery,
    MessageAttachment, MessageAudience as StoreMessageAudience, MissionRecord,
    ReassignmentDrainPolicy as StoreReassignmentDrainPolicy, ReparentCheckSnapshot,
    RequestAgentReassignmentRequest, RequestInterruptionRequest, ReviseGoalRequest,
    ReviseMissionRequest, SearchConversationsQuery as StoreSearchConversationsQuery,
    SendHumanMessageRequest,
};
use unleash_store::decisions::{
    ClosureCheckSnapshot, ClosureVerdict, DirectDelegationSnapshot, DomainDecisionKind,
    DomainDecisionRecord, HierarchyAgentSnapshot, ListDecisionsQuery as StoreListDecisionsQuery,
    RecordGoalDecisionRequest, RecordMissionDecisionRequest, looks_like_direct_delegation_payload,
    parse_direct_delegation_payload,
};
use unleash_store::guided_setup::{
    ApplyGuidedSetupRequest, CreateGuidedSetupDraftRequest, GuidedModelPolicy, GuidedSetupDocument,
    GuidedSetupDraftDetail, GuidedSetupValidationRecord, GuidedTemplateDescriptor,
    GuidedValidationStatus, ListGuidedTemplatesQuery as StoreListGuidedTemplatesQuery,
    SaveGuidedSetupDraftRequest, SetupPreview, ValidateGuidedSetupRequest,
};
use unleash_store::knowledge_index::{
    DependencyEdgeRecord, DependencyEdgeState, KnowledgeCommandContext,
    ListDependenciesQuery as StoreListDependenciesQuery, RequestDependencyRequest,
};
use unleash_store::workflow_simulations::RequestCorrectionRequest;
use unleash_store::{
    AggregateKind, CallerRole, CommandMutation, CommitOutcome, EventAppendSpec,
    PrepareObjectRequest, PublishObjectReferenceRequest, ReceiptInspectionOutcome,
    SnapshotProjection, StoreError, UnleashStore,
};
use uuid::Uuid;

use crate::auth::AuthenticatedSession;
use crate::error::{domain_error_to_ipc_error, store_error_to_ipc_error};

use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, PreparedCommand, decode_command_payload,
    decode_payload, decode_query_payload, internal_ipc_error, invalid_projection,
    publish_command_events, publish_committed_events_ordered, query_projection_response,
    run_prepared_command, simple_prepared_command, split_commit_outcome,
};

const DEFAULT_PAGE_SIZE: u32 = 50;
const MAX_PAGE_SIZE: u32 = 100;

pub(super) async fn try_dispatch(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    req: DispatchRequest<'_>,
) -> Option<Result<DispatchResponse, IpcError>> {
    crate::scheduler_wakeup::ensure_harness_progress_policy_registered();
    match req {
        DispatchRequest::Query(query) => try_dispatch_query(state, session, query)
            .await
            .map(|res| res.map(DispatchResponse::Query)),
        DispatchRequest::Command { cmd, permit } => {
            try_dispatch_command(state, session, cmd, permit)
                .await
                .map(|res| res.map(DispatchResponse::Command))
        }
    }
}

async fn try_dispatch_query(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Option<Result<QueryResponse, IpcError>> {
    match query.query_type.as_str() {
        "GetAgent" => Some(query_agent(state, session, query).await),
        "GetInvocation" => Some(query_invocation(state, session, query).await),
        "GetGoal" => Some(query_get_goal(state, session, query).await),
        "ListGoals" => Some(query_list_goals(state, session, query).await),
        "GetMission" => Some(query_get_mission(state, session, query).await),
        "ListMissions" => Some(query_list_missions(state, session, query).await),
        "ListAgents" => Some(query_list_agents(state, session, query).await),
        "ListInvocations" => Some(query_list_invocations(state, session, query).await),
        "GetInvocationManifest" => Some(query_invocation_manifest(state, session, query).await),
        "ListAssignments" => Some(query_list_assignments(state, session, query).await),
        "GetDependency" => Some(query_get_dependency(state, session, query).await),
        "ListDependencies" => Some(query_list_dependencies(state, session, query).await),
        "GetConversation" => Some(query_get_conversation(state, session, query).await),
        "ListConversations" => Some(query_list_conversations(state, session, query).await),
        "GetMessage" => Some(query_get_message(state, session, query).await),
        "SearchConversations" => Some(query_search_conversations(state, session, query).await),
        "GetDecision" => Some(query_get_decision(state, session, query).await),
        "ListDecisions" => Some(query_list_decisions(state, session, query).await),
        "ListGuidedTemplates" => Some(query_list_guided_templates(state, query).await),
        "GetGuidedSetupDraft" => Some(query_get_guided_setup_draft(state, session, query).await),
        "GetGuidedSetupValidation" => {
            Some(query_get_guided_setup_validation(state, session, query).await)
        }
        "GetSetupPreview" => Some(query_get_setup_preview(state, session, query).await),
        _ => None,
    }
}

async fn try_dispatch_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    permit: &Arc<OwnedSemaphorePermit>,
) -> Option<Result<CommandReceipt, IpcError>> {
    match cmd.command_type.as_str() {
        "CreateAgent" | "AssignTask" => {
            Some(handle_agent_task_command(state, session, cmd, permit).await)
        }
        "AssignMission" => Some(match prepare_assign_mission(session, cmd.clone()) {
            Ok(prepared) => run_prepared_command(state, session, prepared).await,
            Err(err) => Err(err),
        }),
        "PauseMission" | "ResumeMission" | "CancelMission" => Some(
            match prepare_mission_transition_command(state, session, cmd.clone()).await {
                Ok(prepared) => run_prepared_command(state, session, prepared).await,
                Err(err) => Err(err),
            },
        ),
        "CreateGoal" => Some(handle_create_goal(state, session, cmd.clone()).await),
        "ReviseGoal" => Some(handle_revise_goal(state, session, cmd).await),
        "ReviseMission" => Some(handle_revise_mission(state, session, cmd).await),
        "RequestAgentReassignment" => {
            Some(handle_request_agent_reassignment(state, session, cmd).await)
        }
        "RequestDependency" => Some(handle_request_dependency(state, session, cmd).await),
        "SendHumanMessage" => Some(handle_send_human_message(state, session, cmd).await),
        "RequestInterruption" => Some(handle_request_interruption(state, session, cmd).await),
        "RequestCorrection" => Some(handle_request_correction(state, session, cmd).await),
        "RecordGoalDecision" => Some(handle_record_goal_decision(state, session, cmd).await),
        "RecordMissionDecision" => Some(handle_record_mission_decision(state, session, cmd).await),
        "CreateGuidedSetupDraft" => Some(handle_create_guided_draft(state, session, cmd).await),
        "SaveGuidedSetupDraft" => Some(handle_save_guided_draft(state, session, cmd).await),
        "ValidateGuidedSetup" => Some(handle_validate_guided_setup(state, session, cmd).await),
        "ApplyGuidedSetup" => Some(handle_apply_guided_setup(state, session, cmd).await),
        _ => None,
    }
}

async fn handle_agent_task_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    permit: &Arc<OwnedSemaphorePermit>,
) -> Result<CommandReceipt, IpcError> {
    let event_count = if cmd.command_type == "CreateAgent" {
        1
    } else {
        2
    };
    let outcome = commit_agent_task_command(Arc::clone(&state.store), session, cmd.clone()).await?;
    let (receipt, newly_committed) = split_commit_outcome(outcome);

    // A replay can renew an expired or interrupted observation of the same queued invocation.
    // The observation is registered before publication: the scheduler turn woken by
    // `InvocationQueued` then leaves this invocation to its own observer.
    if cmd.command_type == "AssignTask" && receipt.state == ReceiptState::Accepted {
        let invocation = receipt
            .result_ref
            .as_deref()
            .and_then(|reference| reference.strip_prefix("invocation:"))
            .and_then(|id| id.parse().ok());
        if let Some(invocation) = invocation {
            state.start_invocation_eligibility_observation(invocation, Arc::clone(permit));
        } else {
            tracing::warn!(
                command_id = %receipt.command_id,
                "Référence d'invocation absente du reçu d'affectation"
            );
        }
    }

    publish_command_events(state, &receipt, event_count, newly_committed, false).await;
    Ok(receipt)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentQuery {
    agent_id: unleash_domain::AgentId,
}

async fn query_agent(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: AgentQuery = decode_query_payload(query)?;
    let store = Arc::clone(&state.store);
    let project_id = query.project_id;
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.get_agent_snapshot(payload.agent_id, project_id, allowed.as_ref())
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de l’agent interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    query_projection_response(query.request_id, projection)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InvocationQuery {
    invocation_id: unleash_domain::InvocationId,
    #[serde(default)]
    after_attempt_ordinal: i64,
    #[serde(default = "default_invocation_attempt_limit")]
    limit: u16,
}

const fn default_invocation_attempt_limit() -> u16 {
    50
}

async fn query_invocation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: InvocationQuery = decode_query_payload(query)?;
    let store = Arc::clone(&state.store);
    let project_id = query.project_id;
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.get_invocation_snapshot(
            args.invocation_id,
            project_id,
            allowed.as_ref(),
            args.after_attempt_ordinal,
            args.limit,
        )
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de l’invocation interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    query_projection_response(query.request_id, projection)
}

async fn commit_agent_task_command(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let id = command.command_id;
    if !matches!(
        session.client_kind,
        unleash_protocol::ClientKind::Cli
            | unleash_protocol::ClientKind::Tui
            | unleash_protocol::ClientKind::Gui
    ) {
        return Err(store_error_to_ipc_error(
            &StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message:
                    "CreateAgent/AssignTask réservé aux sessions opérateurs ou agents habilités"
                        .to_owned(),
            },
            Some(id),
        ));
    }
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let allowed = session.allowed_projects.clone();
    tokio::task::spawn_blocking(move || {
        let authority = store
            .resolve_create_agent_caller(&actor_id, &actor_ref)
            .map_err(|e| store_error_to_ipc_error(&e, Some(id)))?;
        if command.command_type == "CreateAgent"
            && command.payload.get("mode").and_then(Value::as_str)
                == Some("bootstrap_project_leader")
        {
            if let Some(allowed_set) = allowed.as_ref()
                && !command.project_id.is_some_and(|p| allowed_set.contains(&p))
            {
                return Err(hidden_or_not_found(Some(id)));
            }
            return store
                .bootstrap_project_leader(command, authority, |snap| {
                    let creator = orch_hierarchy::CreatorAuthority::HumanOperator;
                    orch_hierarchy::check(&orch_hierarchy::HierarchyMutation::CreateAgent {
                        new_agent_id: snap.agent_id,
                        new_level: AgentLevel::NPlus2,
                        target_project_id: Some(snap.project_id),
                        organization_parent_id: None,
                        owner_agent_id: None,
                        creator: &creator,
                        mission: None,
                        ancestor_chain: &[],
                        proposed_owner_node: None,
                    })
                    .map(|_| ())
                    .map_err(|error| hierarchy_error_to_store(&error))
                })
                .map_err(|error| map_store_or_hidden(&error, Some(id)));
        }
        if command.command_type == "CreateAgent"
            && looks_like_direct_delegation_payload(&command.payload)
        {
            if let Some(allowed_set) = allowed.as_ref()
                && !command.project_id.is_some_and(|p| allowed_set.contains(&p))
            {
                return Err(hidden_or_not_found(Some(id)));
            }
            let coords = parse_direct_delegation_payload(&command.payload)
                .map_err(|e| store_error_to_ipc_error(&e, Some(id)))?;
            return store
                .create_agent_direct_delegation(
                    command,
                    authority,
                    coords,
                    validate_direct_delegation_with_harness,
                )
                .map_err(|error| map_store_or_hidden(&error, Some(id)));
        }
        let res = if command.command_type == "CreateAgent" {
            store.create_agent_from_task(command, authority)
        } else {
            store.assign_published_task(command, authority)
        };
        res.map_err(|error| store_error_to_ipc_error(&error, Some(id)))
    })
    .await
    .map_err(|error| {
        internal_ipc_error(&format!("Join error agent task command: {error}"), Some(id))
    })?
}

fn validate_direct_delegation_with_harness(
    snap: &DirectDelegationSnapshot,
) -> Result<(), StoreError> {
    let new_level = orch_hierarchy::parse_level(&snap.requested_level)
        .map_err(|e| hierarchy_error_to_store(&e))?;

    let creator = if snap.caller.role == CallerRole::Agent {
        let caller_ag = snap
            .caller_agent
            .as_ref()
            .ok_or_else(|| StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: "agent appelant introuvable pour CreateAgent".to_owned(),
            })?;
        orch_hierarchy::CreatorAuthority::Agent {
            agent_id: caller_ag.agent_id,
            level: orch_hierarchy::parse_level(&caller_ag.level)
                .map_err(|e| hierarchy_error_to_store(&e))?,
            state: parse_agent_state_for_hierarchy(&caller_ag.state)?,
            project_id: caller_ag.project_id,
        }
    } else {
        orch_hierarchy::CreatorAuthority::HumanOperator
    };

    let ancestor_nodes: Vec<orch_hierarchy::AgentNode> = snap
        .ancestor_chain
        .iter()
        .map(snapshot_to_hierarchy_node)
        .collect::<Result<_, _>>()?;
    let proposed_owner_node = snap
        .proposed_owner
        .as_ref()
        .map(snapshot_to_hierarchy_node)
        .transpose()?;

    let current_effective_owner = if let Some(ag) = snap
        .mission_owner_agent_id
        .or(snap.mission_leader_agent_id)
        .or(snap.prior_delegated_owner_agent_id)
    {
        orch_hierarchy::EffectiveMissionOwner::Agent(ag)
    } else if let Some(user_id) = &snap.mission_owner_user_id {
        orch_hierarchy::EffectiveMissionOwner::HumanPrincipal(user_id.clone())
    } else {
        orch_hierarchy::EffectiveMissionOwner::Unassigned
    };

    let mission_spec = orch_hierarchy::MissionOwnershipSpec {
        mission_id: snap.mission_id,
        project_id: snap.mission_project_id,
        current_effective_owner,
        current_leader_agent_id: snap.mission_leader_agent_id,
    };

    let _checked = orch_hierarchy::check(&orch_hierarchy::HierarchyMutation::CreateAgent {
        new_agent_id: snap.target_agent_id,
        new_level,
        target_project_id: Some(snap.target_project_id),
        organization_parent_id: snap.ancestor_chain.first().map(|parent| parent.agent_id),
        owner_agent_id: proposed_owner_node.as_ref().map(|n| n.agent_id),
        creator: &creator,
        mission: Some(&mission_spec),
        ancestor_chain: &ancestor_nodes,
        proposed_owner_node: proposed_owner_node.as_ref(),
    })
    .map_err(|e| hierarchy_error_to_store(&e))?;

    validate_delegation_decision_with_harness(snap)
}

fn validate_delegation_decision_with_harness(
    snap: &DirectDelegationSnapshot,
) -> Result<(), StoreError> {
    let authority = if snap.caller.role == CallerRole::Agent {
        let caller_ag = snap
            .caller_agent
            .as_ref()
            .ok_or_else(|| StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: "agent appelant introuvable pour CreateAgent".to_owned(),
            })?;
        orch_decision::DecisionAuthority::Agent {
            agent_id: caller_ag.agent_id,
            level: orch_hierarchy::parse_level(&caller_ag.level)
                .map_err(|e| hierarchy_error_to_store(&e))?,
            owner_epoch: snap.mission_owner_epoch,
            active: parse_agent_state_for_hierarchy(&caller_ag.state)? != AgentState::Retired,
        }
    } else {
        orch_decision::DecisionAuthority::HumanOperator {
            principal_id: snap.caller.actor_id.as_str(),
        }
    };

    let subject_state = match snap.mission_state.as_str() {
        "succeeded" | "failed" | "cancelled" => orch_decision::SubjectLifecycle::Terminal,
        "blocked" => orch_decision::SubjectLifecycle::Blocked,
        "paused" => orch_decision::SubjectLifecycle::Paused,
        _ => orch_decision::SubjectLifecycle::Active,
    };

    let proposal = orch_decision::DecisionProposal {
        command_type: "CreateAgent",
        reason: &snap.objective,
        authority,
        required_min_level: Some(AgentLevel::NPlus2),
        expected_agent_owner: snap
            .mission_owner_agent_id
            .or(snap.prior_delegated_owner_agent_id),
        human_override: snap.operator_decision,
        subject_state,
        expected_revision: snap.requested_mission_revision,
        current_revision: snap.mission_revision,
        reviewed_revision: Some(snap.requested_mission_revision),
        expected_owner_epoch: Some(snap.mission_owner_epoch),
        current_owner_epoch: Some(snap.mission_owner_epoch),
        model_calls_forbidden: snap.model_calls_forbidden,
        requires_agent_decision: snap.caller.role == CallerRole::Agent,
        evidence: match &snap.evidence {
            Some(evidence) => orch_decision::EvidenceBundleCheck {
                bundle_id: Some(&evidence.evidence_id),
                required: true,
                expected_digest: evidence.expected_digest,
                observed_digest: evidence.observed_digest,
                available: evidence.available,
                matches_subject_scope: evidence.project_id == Some(snap.target_project_id)
                    && evidence.mission_id.is_none_or(|m| m == snap.mission_id),
            },
            None => orch_decision::EvidenceBundleCheck {
                bundle_id: None,
                required: !snap.operator_decision,
                expected_digest: None,
                observed_digest: None,
                available: false,
                matches_subject_scope: false,
            },
        },
        budget: orch_decision::BudgetConstraintCheck {
            chain_stalled: snap.chain_stalled,
            consecutive_turns: snap.chain_consecutive_turns,
            max_no_progress_turns: Some(snap.chain_max_no_progress_turns),
            commands_used_in_invocation: 0,
            max_commands_per_invocation: None,
            remaining_budget_micros: None,
        },
    };
    let _reduced = orch_decision::reduce(&proposal).map_err(|e| decision_error_to_store(&e))?;
    Ok(())
}

fn validate_reparent_with_harness(snap: &ReparentCheckSnapshot) -> Result<(), StoreError> {
    let agent_node = snapshot_to_hierarchy_node(&snap.agent)?;
    let ancestor_nodes: Vec<orch_hierarchy::AgentNode> = snap
        .ancestor_chain
        .iter()
        .map(snapshot_to_hierarchy_node)
        .collect::<Result<_, _>>()?;
    let child_levels: Vec<AgentLevel> = snap
        .child_levels
        .iter()
        .map(|lvl| orch_hierarchy::parse_level(lvl).map_err(|e| hierarchy_error_to_store(&e)))
        .collect::<Result<_, _>>()?;
    let _checked = orch_hierarchy::check(&orch_hierarchy::HierarchyMutation::ReparentAgent {
        agent: &agent_node,
        new_parent_id: snap.new_parent_id,
        ancestor_chain: &ancestor_nodes,
        descendant_max_depth: snap.descendant_max_depth,
        child_levels: &child_levels,
    })
    .map_err(|e| hierarchy_error_to_store(&e))?;
    Ok(())
}

fn validate_closure_with_harness(snap: &ClosureCheckSnapshot) -> Result<(), StoreError> {
    let subject_kind = match snap.subject_kind.as_str() {
        "goal" => orch_closure::ClosureSubjectKind::Goal,
        "mission" => orch_closure::ClosureSubjectKind::Mission,
        other => {
            return Err(StoreError::InvariantViolation(format!(
                "sujet de clôture inconnu : '{other}'"
            )));
        }
    };
    let policy = match snap.policy {
        StoreCompletionPolicy::Mechanical => CompletionPolicy::Mechanical,
        StoreCompletionPolicy::Human => CompletionPolicy::Human,
        StoreCompletionPolicy::OwnerAgent => CompletionPolicy::OwnerAgent,
    };
    let subject_state = match snap.subject_state.as_str() {
        "achieved" | "succeeded" | "failed" | "cancelled" => {
            orch_decision::SubjectLifecycle::Terminal
        }
        "blocked" => orch_decision::SubjectLifecycle::Blocked,
        "paused" => orch_decision::SubjectLifecycle::Paused,
        _ => orch_decision::SubjectLifecycle::Active,
    };
    let verdict = match snap.verdict {
        ClosureVerdict::Accept => orch_closure::ClosureVerdictKind::Accept,
        ClosureVerdict::Rework => orch_closure::ClosureVerdictKind::Rework,
        ClosureVerdict::Escalate => orch_closure::ClosureVerdictKind::Escalate,
        ClosureVerdict::Fail => orch_closure::ClosureVerdictKind::Fail,
    };
    let decider = match snap.decider_principal_kind.as_str() {
        "user" => orch_closure::ClosureDecider::Human {
            principal_id: &snap.decider_principal_id,
            is_subject_owner: snap
                .subject_owner_user_id
                .as_deref()
                .is_none_or(|owner| owner == snap.decider_principal_id),
            explicit_override: snap.human_override,
        },
        "system" | "service" => orch_closure::ClosureDecider::HarnessSystem {
            principal_id: &snap.decider_principal_id,
        },
        "agent" => {
            let agent_raw = snap
                .decider_principal_id
                .strip_prefix("agent:")
                .unwrap_or(&snap.decider_principal_id);
            let agent_id =
                agent_raw
                    .parse::<AgentId>()
                    .map_err(|_| StoreError::CapabilityDenied {
                        reason: ReasonCode::DecisionAuthorityRequired,
                        message: "identifiant d'agent décideur invalide".to_owned(),
                    })?;
            orch_closure::ClosureDecider::Agent {
                principal_id: &snap.decider_principal_id,
                agent_id,
                assignment_epoch: snap.expected_owner_epoch,
            }
        }
        other => {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::DecisionAuthorityRequired,
                message: format!("type de principal '{other}' non autorisé pour cette clôture"),
            });
        }
    };
    let input = orch_closure::ClosureCheckInput {
        subject_kind,
        policy,
        subject_state,
        expected_revision: snap.expected_revision,
        reviewed_revision: snap.reviewed_revision,
        current_revision: snap.current_revision,
        expected_owner_epoch: snap.expected_owner_epoch,
        current_owner_epoch: snap.current_owner_epoch,
        subject_owner_agent_id: snap.subject_owner_agent_id,
        model_policy: snap.model_policy,
        verdict,
        criteria_satisfied: snap.criteria_satisfied,
        has_unresolved_effects: snap.unresolved_action_id.is_some(),
        is_quiescent: snap.is_quiescent,
        decider,
        reason: &snap.reason,
    };
    let _checked = orch_closure::check(&input).map_err(|e| closure_error_to_store(&e, snap))?;
    Ok(())
}

fn closure_error_to_store(
    err: &orch_closure::ClosureError,
    snap: &ClosureCheckSnapshot,
) -> StoreError {
    let msg = err.to_string();
    match err {
        orch_closure::ClosureError::EmptyReason => StoreError::InvalidArgument {
            reason: None,
            message: msg,
        },
        orch_closure::ClosureError::TerminalSubject => StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: msg,
        },
        orch_closure::ClosureError::RevisionConflict {
            expected, current, ..
        } => StoreError::RevisionConflict {
            current_revision: *current,
            expected_revision: *expected,
            command_id: None,
        },
        orch_closure::ClosureError::OwnerEpochChanged { .. } => StoreError::ContractViolation {
            reason: Some(ReasonCode::OwnerEpochChanged),
            message: msg,
        },
        orch_closure::ClosureError::ForbiddenModelPolicyRequiresNonAgentClosure => {
            StoreError::ContractViolation {
                reason: Some(ReasonCode::AutomationModePolicyMismatch),
                message: msg,
            }
        }
        orch_closure::ClosureError::AuthorityDenied { .. } => StoreError::CapabilityDenied {
            reason: ReasonCode::DecisionAuthorityRequired,
            message: msg,
        },
        orch_closure::ClosureError::UnresolvedEffect => StoreError::ActionOutcomeUnknown {
            action_id: snap
                .unresolved_action_id
                .unwrap_or_else(|| ActionId::from_uuid(Uuid::nil())),
            detail: msg,
        },
        orch_closure::ClosureError::NotQuiescent | orch_closure::ClosureError::DoneNotMet => {
            StoreError::ContractViolation {
                reason: Some(ReasonCode::DoneNotMet),
                message: msg,
            }
        }
    }
}

fn snapshot_to_hierarchy_node(
    snap: &HierarchyAgentSnapshot,
) -> Result<orch_hierarchy::AgentNode, StoreError> {
    Ok(orch_hierarchy::AgentNode {
        agent_id: snap.agent_id,
        level: orch_hierarchy::parse_level(&snap.level)
            .map_err(|e| hierarchy_error_to_store(&e))?,
        state: parse_agent_state_for_hierarchy(&snap.state)?,
        project_id: snap.project_id,
        organization_parent_id: snap.organization_parent_id,
    })
}

fn parse_agent_state_for_hierarchy(raw: &str) -> Result<AgentState, StoreError> {
    match raw {
        "dormant" => Ok(AgentState::Dormant),
        "eligible" => Ok(AgentState::Eligible),
        "active" => Ok(AgentState::Active),
        "blocked" => Ok(AgentState::Blocked),
        "paused" => Ok(AgentState::Paused),
        "retired" => Ok(AgentState::Retired),
        other => Err(StoreError::InvariantViolation(format!(
            "état agent inconnu : '{other}'"
        ))),
    }
}

fn hierarchy_error_to_store(err: &orch_hierarchy::HierarchyError) -> StoreError {
    let msg = err.to_string();
    match err {
        orch_hierarchy::HierarchyError::CycleDetected { .. } => StoreError::ContractViolation {
            reason: Some(ReasonCode::DependencyCycle),
            message: msg,
        },
        orch_hierarchy::HierarchyError::MultipleEffectiveOwners { .. }
        | orch_hierarchy::HierarchyError::OwnerCannotBeLevelN { .. }
        | orch_hierarchy::HierarchyError::RetiredOwner { .. }
        | orch_hierarchy::HierarchyError::MissingOwner => StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: msg,
        },
        orch_hierarchy::HierarchyError::CreatorNotAuthorized { .. } => {
            StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: msg,
            }
        }
        orch_hierarchy::HierarchyError::RetiredTargetAgent { .. } => {
            StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: msg,
            }
        }
        orch_hierarchy::HierarchyError::UnknownLevel { .. }
        | orch_hierarchy::HierarchyError::FourthLevelForbidden { .. }
        | orch_hierarchy::HierarchyError::InvalidParentRank { .. }
        | orch_hierarchy::HierarchyError::MissingParent { .. }
        | orch_hierarchy::HierarchyError::RetiredParent { .. }
        | orch_hierarchy::HierarchyError::MissingMissionForLevelN
        | orch_hierarchy::HierarchyError::ProjectScopeMismatch { .. } => {
            StoreError::InvalidArgument {
                reason: None,
                message: msg,
            }
        }
    }
}

fn decision_error_to_store(err: &orch_decision::DecisionError) -> StoreError {
    let msg = err.to_string();
    match err {
        orch_decision::DecisionError::EmptyReason { .. }
        | orch_decision::DecisionError::MissingEvidenceBundle { .. } => {
            StoreError::InvalidArgument {
                reason: None,
                message: msg,
            }
        }
        orch_decision::DecisionError::ModelCallsForbidden => StoreError::CapabilityDenied {
            reason: ReasonCode::ModelCallsForbidden,
            message: msg,
        },
        orch_decision::DecisionError::TerminalSubject => StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: msg,
        },
        orch_decision::DecisionError::RevisionConflict { expected, current }
        | orch_decision::DecisionError::StaleReviewedRevision {
            reviewed: expected,
            current,
        } => StoreError::RevisionConflict {
            current_revision: *current,
            expected_revision: *expected,
            command_id: None,
        },
        orch_decision::DecisionError::StaleOwnerEpoch { .. } => StoreError::ContractViolation {
            reason: Some(ReasonCode::OwnerEpochChanged),
            message: msg,
        },
        orch_decision::DecisionError::AuthorityDenied { .. } => StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: msg,
        },
        orch_decision::DecisionError::EvidenceBundleUnavailable { .. }
        | orch_decision::DecisionError::EvidenceDigestMismatch { .. } => {
            StoreError::EvidenceUnavailable(msg)
        }
        orch_decision::DecisionError::EvidenceScopeMismatch { .. } => StoreError::NotFound(msg),
        orch_decision::DecisionError::ChainStalled { .. } => StoreError::ContractViolation {
            reason: Some(ReasonCode::LoopExhausted),
            message: msg,
        },
        orch_decision::DecisionError::BudgetExceeded { .. } => StoreError::BudgetExhausted {
            account_id: "decision_chain".to_owned(),
        },
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssignMissionPayload {
    #[serde(rename = "completion_policy")]
    _completion_policy: Option<String>,
    #[serde(rename = "state")]
    _state: Option<String>,
    #[serde(rename = "goal_id")]
    _goal_id: Option<Uuid>,
    #[serde(rename = "scopes")]
    _scopes: Option<std::collections::BTreeMap<String, unleash_protocol::MissionScopeSelector>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MissionTransitionPayload {
    #[serde(rename = "reason")]
    _reason: Option<String>,
}

pub(super) fn validate_mission_command_payload(cmd: &CommandEnvelope) -> Result<(), IpcError> {
    let valid = match cmd.command_type.as_str() {
        "AssignMission" => decode_payload::<AssignMissionPayload>(&cmd.payload).is_ok(),
        "PauseMission" | "ResumeMission" | "CancelMission" => {
            decode_payload::<MissionTransitionPayload>(&cmd.payload).is_ok()
        }
        _ => true,
    };
    if valid {
        Ok(())
    } else {
        Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Payload de commande invalide",
            RetryClass::Never,
        )
        .with_command_id(cmd.command_id))
    }
}

#[derive(Debug)]
pub(super) struct AssignMissionFields {
    pub(super) project_id: ProjectId,
    pub(super) mission_id: MissionId,
    pub(super) goal_id: Option<unleash_domain::GoalId>,
    pub(super) completion_policy: CompletionPolicy,
    pub(super) initial_state: MissionState,
}

pub(super) fn parse_assign_mission_fields(
    cmd: &CommandEnvelope,
) -> Result<AssignMissionFields, IpcError> {
    let cid = cmd.command_id;
    let project_id = cmd.project_id.ok_or_else(|| {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "AssignMission requiert project_id",
            RetryClass::Never,
        )
        .with_command_id(cid)
    })?;
    let completion_policy = match cmd.payload.get("completion_policy").and_then(Value::as_str) {
        None | Some("mechanical") => CompletionPolicy::Mechanical,
        Some("human") => CompletionPolicy::Human,
        Some("owner_agent") => CompletionPolicy::OwnerAgent,
        Some(_) => {
            return Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "completion_policy inconnue",
                RetryClass::Never,
            )
            .with_command_id(cid));
        }
    };
    let initial_state = match cmd.payload.get("state").and_then(Value::as_str) {
        None | Some("active") => MissionState::Active,
        Some("proposed") => MissionState::Proposed,
        Some("ready") => MissionState::Ready,
        Some(_) => {
            return Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "État initial de mission invalide pour AssignMission",
                RetryClass::Never,
            )
            .with_command_id(cid));
        }
    };
    let goal_id = cmd
        .payload
        .get("goal_id")
        .and_then(Value::as_str)
        .map(|s| Uuid::parse_str(s).map(unleash_domain::GoalId::from_uuid))
        .transpose()
        .map_err(|err| {
            IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                format!("goal_id invalide : {err}"),
                RetryClass::Never,
            )
            .with_command_id(cid)
        })?;
    Ok(AssignMissionFields {
        project_id,
        mission_id: MissionId::from_uuid(cmd.aggregate_id),
        goal_id,
        completion_policy,
        initial_state,
    })
}

fn prepare_assign_mission(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    validate_mission_command_payload(&cmd)?;
    let correlation_id = cmd.request_id.as_uuid();
    let fields = parse_assign_mission_fields(&cmd)?;
    let project_id = fields.project_id;
    let mission_id = fields.mission_id;
    let goal_id = fields.goal_id;
    let completion_policy = fields.completion_policy;
    let initial_state = fields.initial_state;

    let mut ev_payload = Map::new();
    ev_payload.insert(
        String::from("completion_policy"),
        Value::String(completion_policy.to_string()),
    );
    ev_payload.insert(
        String::from("state"),
        Value::String(initial_state.to_string()),
    );

    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::Mission,
        ReceiptState::Accepted,
        None,
        CommandMutation::CreateMission {
            mission_id,
            goal_id,
            project_id,
            owner_principal_id: Some(session.actor_ref.clone()),
            owner_agent_id: None,
            completion_policy,
            state: initial_state,
        },
        vec![EventAppendSpec {
            event_type: String::from("MissionAssigned"),
            aggregate_type: AggregateKind::Mission,
            aggregate_id: mission_id.as_uuid(),
            aggregate_revision: Revision::new(1),
            project_id: Some(project_id),
            correlation_id,
            causation_kind: EventCausationKind::Command,
            causation_id: None,
            payload: ev_payload,
            sensitivity: Sensitivity::Project,
            outbox_destinations: Vec::new(),
        }],
    ))
}

async fn prepare_mission_transition_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    validate_mission_command_payload(&cmd)?;
    let cid = cmd.command_id;
    let mission_id = MissionId::from_uuid(cmd.aggregate_id);
    let correlation_id = cmd.request_id.as_uuid();
    let (target_state, event_type) = match cmd.command_type.as_str() {
        "PauseMission" => (MissionState::Paused, "MissionPaused"),
        "ResumeMission" => (MissionState::Active, "MissionResumed"),
        "CancelMission" => (MissionState::Cancelled, "MissionCancelled"),
        other => {
            return Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                format!("Transition mission inconnue : '{other}'"),
                RetryClass::Never,
            )
            .with_command_id(cid));
        }
    };

    let event_project_id =
        check_mission_transition_preconditions(state, session, &cmd, mission_id, target_state)
            .await?;

    let next_rev = cmd.expected_revision.next();
    let mut ev_payload = Map::new();
    ev_payload.insert(
        String::from("target_state"),
        Value::String(target_state.to_string()),
    );
    if let Some(reason) = cmd.payload.get("reason") {
        ev_payload.insert(String::from("reason"), reason.clone());
    }

    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::Mission,
        ReceiptState::Accepted,
        None,
        CommandMutation::TransitionMission {
            mission_id,
            target_state,
        },
        vec![EventAppendSpec {
            event_type: String::from(event_type),
            aggregate_type: AggregateKind::Mission,
            aggregate_id: mission_id.as_uuid(),
            aggregate_revision: next_rev,
            project_id: event_project_id,
            correlation_id,
            causation_kind: EventCausationKind::Command,
            causation_id: None,
            payload: ev_payload,
            sensitivity: Sensitivity::Project,
            outbox_destinations: Vec::new(),
        }],
    ))
}

async fn check_mission_transition_preconditions(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    mission_id: MissionId,
    target_state: MissionState,
) -> Result<Option<ProjectId>, IpcError> {
    // Important (`T-F001-005`) : la vérification d'authority_generation et la détection d'idempotence
    // (ou de conflit d'idempotence) doivent passer AVANT toute pré-vérification d'état mission
    // qui rejetterait un retry valide post-coupure.
    let cid = cmd.command_id;
    let store_ref = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let env_auth = cmd.authority_generation;
    let env_proj = cmd.project_id;
    let expected_rev = cmd.expected_revision;

    tokio::task::spawn_blocking(move || {
        let daemon = store_ref
            .daemon_state()
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        if env_auth != daemon.authority_generation {
            return Ok(env_proj);
        }
        match store_ref.inspect_command_receipt(&actor_id, cid) {
            Ok(_) => return Ok(env_proj),
            Err(StoreError::NotFound(_)) => {}
            Err(err) => return Err(store_error_to_ipc_error(&err, Some(cid))),
        }

        let found: Option<(String, String, i64)> = store_ref
            .read_snapshot(|conn, _ctx| {
                rusqlite::OptionalExtension::optional(conn.query_row(
                    "SELECT state, project_id, revision FROM missions WHERE mission_id = ?1",
                    [mission_id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                ))
                .map_err(StoreError::from_rusqlite)
            })
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

        let Some((m_state_str, m_proj_str, m_rev)) = found else {
            return Err(store_error_to_ipc_error(
                &StoreError::NotFound(format!("mission {mission_id}")),
                Some(cid),
            ));
        };

        let cur_rev = Revision::new(u64::try_from(m_rev).unwrap_or(0));
        if cur_rev != expected_rev {
            return Err(store_error_to_ipc_error(
                &StoreError::RevisionConflict {
                    current_revision: cur_rev,
                    expected_revision: expected_rev,
                    command_id: Some(cid),
                },
                Some(cid),
            ));
        }

        let m_proj_uuid = Uuid::parse_str(&m_proj_str).map_err(|e| {
            internal_ipc_error(
                &format!("project_id mission invalide '{m_proj_str}': {e}"),
                Some(cid),
            )
        })?;
        let mission_project_id = ProjectId::from_uuid(m_proj_uuid);
        if let Some(pid) = env_proj
            && pid != mission_project_id
        {
            return Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                format!("project_id {pid} incompatible avec la mission {mission_id}"),
                RetryClass::Never,
            )
            .with_command_id(cid));
        }

        let cur_state = parse_mission_state(&m_state_str)
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        let _ = unleash_domain::transition_mission_state(cur_state, target_state)
            .map_err(|e| domain_error_to_ipc_error(&e, Some(cid)))?;

        Ok(Some(mission_project_id))
    })
    .await
    .map_err(|e| internal_ipc_error(&format!("Join error mission precheck: {e}"), Some(cid)))?
}

fn parse_mission_state(s: &str) -> Result<MissionState, StoreError> {
    match s {
        "proposed" => Ok(MissionState::Proposed),
        "ready" => Ok(MissionState::Ready),
        "active" => Ok(MissionState::Active),
        "paused" => Ok(MissionState::Paused),
        "blocked" => Ok(MissionState::Blocked),
        "succeeded" => Ok(MissionState::Succeeded),
        "failed" => Ok(MissionState::Failed),
        "cancelled" => Ok(MissionState::Cancelled),
        other => Err(StoreError::InvariantViolation(format!(
            "état de mission inconnu en base : '{other}'"
        ))),
    }
}

// ============================================================================
// Helpers communs Wave 3B-B (portée, idempotence filaire, pagination, parsing)
// ============================================================================

const NOT_FOUND_OR_HIDDEN_MSG: &str = "Ressource introuvable ou hors de la portée projet autorisée";

fn invalid_cmd_arg(command_id: CommandId, message: impl Into<String>) -> IpcError {
    IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
        .with_command_id(command_id)
}

fn hidden_or_not_found(command_id: Option<CommandId>) -> IpcError {
    let mut err = IpcError::new(
        ErrorCode::NotFoundOrHidden,
        None,
        NOT_FOUND_OR_HIDDEN_MSG,
        RetryClass::Never,
    );
    if let Some(cid) = command_id {
        err = err.with_command_id(cid);
    }
    err
}

fn map_store_or_hidden(err: &StoreError, command_id: Option<CommandId>) -> IpcError {
    if matches!(err, StoreError::NotFound(_)) {
        hidden_or_not_found(command_id)
    } else {
        store_error_to_ipc_error(err, command_id)
    }
}

async fn publish_command_and_extra_events(
    state: &Arc<DaemonRuntimeState>,
    receipt: &CommandReceipt,
    extra_cursors: &[EventCursor],
    newly_committed: bool,
) {
    if !newly_committed {
        return;
    }
    let mut max_main = receipt.event_cursor;
    for cursor in extra_cursors {
        if cursor.stream_id == max_main.stream_id && cursor.sequence > max_main.sequence {
            max_main = *cursor;
        }
    }
    let hint = 1_usize.saturating_add(extra_cursors.len());
    publish_committed_events_ordered(
        state,
        max_main.stream_id,
        max_main.sequence.as_u64(),
        hint,
        &[],
    )
    .await;
    for cursor in extra_cursors {
        if cursor.stream_id != max_main.stream_id {
            publish_committed_events_ordered(
                state,
                cursor.stream_id,
                cursor.sequence.as_u64(),
                1,
                &[],
            )
            .await;
        }
    }
}

fn ensure_entity_scope(
    allowed_projects: Option<&HashSet<ProjectId>>,
    envelope_project: Option<ProjectId>,
    entity_project: Option<ProjectId>,
    command_id: Option<CommandId>,
) -> Result<Option<ProjectId>, IpcError> {
    if let Some(allowed) = allowed_projects
        && !entity_project.is_some_and(|pid| allowed.contains(&pid))
    {
        return Err(hidden_or_not_found(command_id));
    }
    if let Some(ep) = envelope_project
        && entity_project != Some(ep)
    {
        return Err(hidden_or_not_found(command_id));
    }
    Ok(entity_project.or(envelope_project))
}

fn ensure_matching_aggregate_id(
    aggregate_id: Uuid,
    payload_id: Uuid,
    cid: CommandId,
    label: &str,
) -> Result<(), IpcError> {
    if !aggregate_id.is_nil() && payload_id != aggregate_id {
        return Err(invalid_cmd_arg(
            cid,
            format!("{label} incompatible avec aggregate_id"),
        ));
    }
    Ok(())
}

fn parse_uuid_arg(raw: &str, label: &str, command_id: Option<CommandId>) -> Result<Uuid, IpcError> {
    Uuid::parse_str(raw).map_err(|_| {
        let mut ipc = IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            format!("Identifiant {label} invalide"),
            RetryClass::Never,
        );
        if let Some(cid) = command_id {
            ipc = ipc.with_command_id(cid);
        }
        ipc
    })
}

fn parse_page_args(
    page_size: Option<u32>,
    opaque_cursor: Option<&str>,
) -> Result<(u32, u32), IpcError> {
    let limit = match page_size {
        None => DEFAULT_PAGE_SIZE,
        Some(n) if (1..=MAX_PAGE_SIZE).contains(&n) => n,
        Some(_) => return Err(invalid_projection()),
    };
    let offset = match opaque_cursor {
        None => 0_u32,
        Some(raw) => {
            if raw.is_empty() || raw.len() > 512 {
                return Err(invalid_projection());
            }
            let digits = raw.strip_prefix("p_").ok_or_else(invalid_projection)?;
            digits.parse::<u32>().map_err(|_| invalid_projection())?
        }
    };
    Ok((limit, offset))
}

fn paginate_items<T>(items: Vec<T>, limit: u32, offset: u32) -> (Vec<T>, Option<String>) {
    let total = items.len();
    let off = usize::try_from(offset).unwrap_or(usize::MAX);
    let lim = usize::try_from(limit).unwrap_or(usize::from(u16::MAX));
    let page: Vec<T> = items.into_iter().skip(off).take(lim).collect();
    let next_off = off.saturating_add(page.len());
    let next_cursor = (next_off < total).then(|| format!("p_{next_off}"));
    (page, next_cursor)
}

fn read_watermark_in_conn(conn: &Connection) -> Result<EventCursor, StoreError> {
    let stream_str: String = conn
        .query_row(
            "SELECT stream_id FROM daemon_state WHERE singleton = 1",
            [],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let stream_id: StreamId = stream_str.parse()?;
    let max_seq: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
            [stream_id.to_string()],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    Ok(EventCursor::new(
        stream_id,
        Sequence::new(u64::try_from(max_seq).unwrap_or(0)),
    ))
}

fn zero_cursor() -> EventCursor {
    EventCursor::new(StreamId::from_u128(0), Sequence::new(0))
}

async fn run_blocking_query<T, F>(label: &'static str, work: F) -> Result<T, IpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, IpcError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| internal_ipc_error(&format!("Lecture {label} interrompue"), None))?
}

async fn run_blocking_cmd<T, F>(
    command_id: CommandId,
    label: &'static str,
    work: F,
) -> Result<T, IpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, IpcError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| internal_ipc_error(&format!("Join error {label}"), Some(command_id)))?
}

struct WireDigestMarker {
    wire_digest: Sha256Digest,
    bytes: Vec<u8>,
    marker_hash: Sha256Digest,
}

enum CommandExecutionGate {
    Replay(CommandReceipt),
    ProceedNew(WireDigestMarker),
    ProceedLegacyReplay,
}

impl CommandExecutionGate {
    const fn is_legacy_replay(&self) -> bool {
        matches!(self, Self::ProceedLegacyReplay)
    }

    const fn marker(&self) -> Option<&WireDigestMarker> {
        match self {
            Self::ProceedNew(m) => Some(m),
            Self::Replay(_) | Self::ProceedLegacyReplay => None,
        }
    }
}

fn compute_wire_marker(cmd: &CommandEnvelope) -> Result<WireDigestMarker, IpcError> {
    let wire_digest = compute_command_digest_v2(cmd).map_err(|e| {
        internal_ipc_error(
            &format!("Canonisation JCS commande impossible : {e}"),
            Some(cmd.command_id),
        )
    })?;
    let bytes = format!(r#"{{"wire_digest_v2":"{wire_digest}"}}"#).into_bytes();
    let marker_hash = Sha256Digest::from_bytes(&bytes);
    Ok(WireDigestMarker {
        wire_digest,
        bytes,
        marker_hash,
    })
}

fn read_stored_wire_marker(
    store: &UnleashStore,
    receipt_id: ReceiptId,
    cid: CommandId,
) -> Result<Option<Sha256Digest>, IpcError> {
    store
        .read_snapshot(|conn, _| {
            let hash_opt: Option<String> = conn
                .query_row(
                    "SELECT object_hash
                       FROM object_references
                      WHERE owner_kind = 'command_receipt'
                        AND owner_id = ?1
                        AND source_field = 'wire_digest_v2'
                        AND state = 'live'
                      LIMIT 1",
                    [receipt_id.to_string()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(StoreError::from_rusqlite)?;
            Ok(hash_opt.map(|s| s.parse::<Sha256Digest>()).transpose()?)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

fn begin_command_execution(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandExecutionGate, IpcError> {
    let cid = cmd.command_id;
    let daemon = store
        .daemon_state()
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    if cmd.authority_generation != daemon.authority_generation {
        return Err(store_error_to_ipc_error(
            &StoreError::StaleAuthorityGeneration {
                expected: daemon.authority_generation,
                actual: cmd.authority_generation,
                command_id: Some(cid),
            },
            Some(cid),
        ));
    }
    let marker = compute_wire_marker(cmd)?;
    match store.inspect_command_receipt(&session.actor_id, cid) {
        Err(StoreError::NotFound(_)) => {
            if daemon.mode == DaemonMode::ReadOnlyRecovery {
                return Err(store_error_to_ipc_error(
                    &StoreError::RecoveryInProgress(
                        "Écriture refusée en mode read_only_recovery".to_owned(),
                    ),
                    Some(cid),
                ));
            }
            Ok(CommandExecutionGate::ProceedNew(marker))
        }
        Err(err) => Err(store_error_to_ipc_error(&err, Some(cid))),
        Ok(ReceiptInspectionOutcome::Full(full)) => {
            if let Some(stored_hash) = read_stored_wire_marker(store, full.receipt.receipt_id, cid)?
            {
                if stored_hash == marker.marker_hash {
                    return Ok(CommandExecutionGate::Replay(full.receipt));
                }
                return Err(store_error_to_ipc_error(
                    &StoreError::IdempotencyConflict { command_id: cid },
                    Some(cid),
                ));
            }
            if full.authority_generation != cmd.authority_generation {
                return Err(store_error_to_ipc_error(
                    &StoreError::IdempotencyConflict { command_id: cid },
                    Some(cid),
                ));
            }
            Ok(CommandExecutionGate::ProceedLegacyReplay)
        }
        Ok(ReceiptInspectionOutcome::Tombstone { receipt_id, .. }) => {
            if let Some(stored_hash) = read_stored_wire_marker(store, receipt_id, cid)?
                && stored_hash != marker.marker_hash
            {
                return Err(store_error_to_ipc_error(
                    &StoreError::IdempotencyConflict { command_id: cid },
                    Some(cid),
                ));
            }
            Err(store_error_to_ipc_error(
                &StoreError::IdempotencyWindowExpired {
                    command_id: cid,
                    receipt_id,
                },
                Some(cid),
            ))
        }
    }
}

fn persist_wire_marker(
    store: &UnleashStore,
    receipt_id: ReceiptId,
    marker: &WireDigestMarker,
    cid: CommandId,
) -> Result<(), IpcError> {
    let owner_id = receipt_id.to_string();
    let handle = store
        .prepare_object(PrepareObjectRequest {
            object_hash: marker.marker_hash,
            byte_length: u64::try_from(marker.bytes.len()).unwrap_or(0),
            media_type: String::from("application/json"),
            owner_kind: String::from("command_receipt"),
            owner_id: owner_id.clone(),
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    if !handle.already_live {
        store
            .write_prepared_object_bytes(&handle, &marker.bytes)
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    }
    store
        .publish_object_reference(PublishObjectReferenceRequest {
            object_hash: marker.marker_hash,
            pin_id: handle.pin_id,
            object_generation: handle.object_generation,
            owner_kind: String::from("command_receipt"),
            owner_id,
            source_field: String::from("wire_digest_v2"),
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

fn ensure_principal_registered_sync(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cid: CommandId,
) -> Result<(), IpcError> {
    let daemon = store
        .daemon_state()
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    if daemon.mode == DaemonMode::ReadOnlyRecovery {
        return Err(store_error_to_ipc_error(
            &StoreError::RecoveryInProgress(
                "Enregistrement de principal refusé en mode read_only_recovery".to_owned(),
            ),
            Some(cid),
        ));
    }
    let already = store
        .read_snapshot(|conn, _| {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM principals WHERE principal_id = ?1",
                    [&session.actor_ref],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)?;
            Ok(count > 0)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    if !already {
        store
            .register_principal(&session.actor_ref, "user", session.actor_id.as_str())
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    }
    Ok(())
}

fn deterministic_uuid(ns: &str, actor_id: &str, command_id: CommandId) -> Uuid {
    let seed = format!("{ns}:{actor_id}:{command_id}");
    let digest = Sha256Digest::from_bytes(seed.as_bytes());
    let raw = digest.as_raw_bytes();
    let mut b = [0_u8; 16];
    for (dst, src) in b.iter_mut().zip(raw.iter().copied()) {
        *dst = src;
    }
    if let Some(byte) = b.get_mut(6) {
        *byte = (*byte & 0x0f) | 0x40;
    }
    if let Some(byte) = b.get_mut(8) {
        *byte = (*byte & 0x3f) | 0x80;
    }
    Uuid::from_bytes(b)
}

fn effective_project_filter(
    query_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Option<HashSet<ProjectId>> {
    if let Some(pid) = query_project {
        let mut set = HashSet::new();
        set.insert(pid);
        return Some(set);
    }
    allowed.cloned()
}

fn project_allowed(filter: Option<&HashSet<ProjectId>>, project_id: Option<ProjectId>) -> bool {
    match filter {
        None => true,
        Some(allowed) => project_id.is_some_and(|pid| allowed.contains(&pid)),
    }
}

const fn map_completion_policy_to_store(p: CompletionPolicy) -> StoreCompletionPolicy {
    match p {
        CompletionPolicy::Mechanical => StoreCompletionPolicy::Mechanical,
        CompletionPolicy::Human => StoreCompletionPolicy::Human,
        CompletionPolicy::OwnerAgent => StoreCompletionPolicy::OwnerAgent,
    }
}

const fn map_completion_policy_to_domain(p: StoreCompletionPolicy) -> CompletionPolicy {
    match p {
        StoreCompletionPolicy::Mechanical => CompletionPolicy::Mechanical,
        StoreCompletionPolicy::Human => CompletionPolicy::Human,
        StoreCompletionPolicy::OwnerAgent => CompletionPolicy::OwnerAgent,
    }
}

fn parse_goal_state(raw: &str) -> Result<GoalState, StoreError> {
    match raw {
        "draft" => Ok(GoalState::Draft),
        "active" => Ok(GoalState::Active),
        "blocked" => Ok(GoalState::Blocked),
        "achieved" => Ok(GoalState::Achieved),
        "cancelled" => Ok(GoalState::Cancelled),
        other => Err(StoreError::InvariantViolation(format!(
            "état de goal inconnu en base : '{other}'"
        ))),
    }
}

fn parse_agent_level(raw: &str) -> Result<AgentLevel, StoreError> {
    match raw {
        "N" => Ok(AgentLevel::N),
        "N+1" => Ok(AgentLevel::NPlus1),
        "N+2" => Ok(AgentLevel::NPlus2),
        other => Err(StoreError::InvariantViolation(format!(
            "niveau agent inconnu en base : '{other}'"
        ))),
    }
}

fn parse_agent_state(raw: &str) -> Result<AgentState, StoreError> {
    match raw {
        "dormant" => Ok(AgentState::Dormant),
        "eligible" => Ok(AgentState::Eligible),
        "active" => Ok(AgentState::Active),
        "blocked" => Ok(AgentState::Blocked),
        "paused" => Ok(AgentState::Paused),
        "retired" => Ok(AgentState::Retired),
        other => Err(StoreError::InvariantViolation(format!(
            "état agent inconnu en base : '{other}'"
        ))),
    }
}

fn parse_invocation_state(raw: &str) -> Result<InvocationState, StoreError> {
    match raw {
        "queued" => Ok(InvocationState::Queued),
        "admitted" => Ok(InvocationState::Admitted),
        "running" => Ok(InvocationState::Running),
        "checkpointing" => Ok(InvocationState::Checkpointing),
        "waiting_durable" => Ok(InvocationState::WaitingDurable),
        "reconciling" => Ok(InvocationState::Reconciling),
        "completed" => Ok(InvocationState::Completed),
        "failed" => Ok(InvocationState::Failed),
        "cancelled" => Ok(InvocationState::Cancelled),
        other => Err(StoreError::InvariantViolation(format!(
            "état invocation inconnu en base : '{other}'"
        ))),
    }
}

fn parse_wait_reason(raw: &str) -> Result<WaitReason, StoreError> {
    match raw {
        "waiting_owner" => Ok(WaitReason::WaitingOwner),
        "waiting_children" => Ok(WaitReason::WaitingChildren),
        "authentication" => Ok(WaitReason::Authentication),
        "document_event" => Ok(WaitReason::DocumentEvent),
        "budget" => Ok(WaitReason::Budget),
        "timer" => Ok(WaitReason::Timer),
        other => Err(StoreError::InvariantViolation(format!(
            "wait_reason inconnu en base : '{other}'"
        ))),
    }
}

fn map_message_audience_to_store(
    a: MessageAudience,
    cid: CommandId,
) -> Result<StoreMessageAudience, IpcError> {
    match a {
        MessageAudience::Direct => Ok(StoreMessageAudience::Direct),
        MessageAudience::Mission => Ok(StoreMessageAudience::Mission),
        MessageAudience::N2Visible => Ok(StoreMessageAudience::N2Visible),
        MessageAudience::Project => Ok(StoreMessageAudience::Project),
        _ => Err(invalid_cmd_arg(cid, "Audience de message inconnue")),
    }
}

const fn map_message_audience_to_dto(a: StoreMessageAudience) -> MessageAudience {
    match a {
        StoreMessageAudience::Direct => MessageAudience::Direct,
        StoreMessageAudience::Mission => MessageAudience::Mission,
        StoreMessageAudience::N2Visible => MessageAudience::N2Visible,
        StoreMessageAudience::Project => MessageAudience::Project,
    }
}

fn map_connector_owner_to_store(
    o: ConnectorOwnerType,
) -> Result<StoreConnectorOwnerType, IpcError> {
    match o {
        ConnectorOwnerType::Project => Ok(StoreConnectorOwnerType::Project),
        ConnectorOwnerType::Mission => Ok(StoreConnectorOwnerType::Mission),
        ConnectorOwnerType::Agent => Ok(StoreConnectorOwnerType::Agent),
        ConnectorOwnerType::Run => Ok(StoreConnectorOwnerType::Run),
        ConnectorOwnerType::Role => Ok(StoreConnectorOwnerType::Role),
        ConnectorOwnerType::Skill => Ok(StoreConnectorOwnerType::Skill),
        ConnectorOwnerType::Workflow => Ok(StoreConnectorOwnerType::Workflow),
        _ => Err(invalid_projection()),
    }
}

const fn map_connector_owner_to_dto(o: StoreConnectorOwnerType) -> ConnectorOwnerType {
    match o {
        StoreConnectorOwnerType::Project => ConnectorOwnerType::Project,
        StoreConnectorOwnerType::Mission => ConnectorOwnerType::Mission,
        StoreConnectorOwnerType::Agent => ConnectorOwnerType::Agent,
        StoreConnectorOwnerType::Run => ConnectorOwnerType::Run,
        StoreConnectorOwnerType::Role => ConnectorOwnerType::Role,
        StoreConnectorOwnerType::Skill => ConnectorOwnerType::Skill,
        StoreConnectorOwnerType::Workflow => ConnectorOwnerType::Workflow,
    }
}

const fn map_access_mode_to_dto(m: StoreConnectorAccessMode) -> ConnectorAccessMode {
    match m {
        StoreConnectorAccessMode::ReadOnly => ConnectorAccessMode::ReadOnly,
        StoreConnectorAccessMode::ReadSnapshotPinned => ConnectorAccessMode::ReadSnapshotPinned,
    }
}

const fn map_revision_policy_to_dto(p: StoreConnectorRevisionPolicy) -> RevisionPolicy {
    match p {
        StoreConnectorRevisionPolicy::LatestAtActivation => RevisionPolicy::LatestAtActivation,
        StoreConnectorRevisionPolicy::PinnedRevision => RevisionPolicy::PinnedRevision,
    }
}

fn map_dependency_state_to_store(s: DependencyState) -> Result<DependencyEdgeState, IpcError> {
    match s {
        DependencyState::Pending => Ok(DependencyEdgeState::Pending),
        DependencyState::Satisfied => Ok(DependencyEdgeState::Satisfied),
        DependencyState::Blocked => Ok(DependencyEdgeState::Blocked),
        DependencyState::Cancelled => Ok(DependencyEdgeState::Cancelled),
        _ => Err(invalid_projection()),
    }
}

const fn map_dependency_state_to_dto(s: DependencyEdgeState) -> DependencyState {
    match s {
        DependencyEdgeState::Pending => DependencyState::Pending,
        DependencyEdgeState::Satisfied => DependencyState::Satisfied,
        DependencyEdgeState::Blocked => DependencyState::Blocked,
        DependencyEdgeState::Cancelled => DependencyState::Cancelled,
    }
}

const fn map_validation_status_to_dto(s: GuidedValidationStatus) -> GuidedSetupValidationStatus {
    match s {
        GuidedValidationStatus::Valid => GuidedSetupValidationStatus::Valid,
        GuidedValidationStatus::Invalid => GuidedSetupValidationStatus::Invalid,
        GuidedValidationStatus::NeedsPrerequisites => {
            GuidedSetupValidationStatus::NeedsPrerequisites
        }
    }
}

// ============================================================================
// Projections DTO fermées (mapping Store -> unleas_protocol::dto::*)
// ============================================================================

fn read_goal_title_conn(conn: &Connection, rec: &GoalRecord) -> Result<String, StoreError> {
    let event_payload: Option<String> = conn
        .query_row(
            "SELECT payload_json
               FROM events
              WHERE aggregate_type = 'goal'
                AND aggregate_id = ?1
                AND event_type IN ('GoalCreated', 'GoalRevised')
                AND json_extract(payload_json, '$.title') IS NOT NULL
              ORDER BY sequence DESC
              LIMIT 1",
            [rec.goal_id.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;
    if let Some(json_str) = event_payload {
        let val = serde_json::from_str::<Value>(&json_str)?;
        if let Some(title) = val.get("title").and_then(Value::as_str)
            && !title.trim().is_empty()
        {
            return Ok(title.to_owned());
        }
    }
    let guided_name: Option<String> = conn
        .query_row(
            "SELECT name FROM guided_setup_drafts WHERE content_hash = ?1 LIMIT 1",
            [&rec.definition_ref],
            |r| r.get(0),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;
    if let Some(name) = guided_name
        && !name.trim().is_empty()
    {
        return Ok(name);
    }
    Ok(rec.definition_ref.clone())
}

fn project_goal(conn: &Connection, rec: GoalRecord) -> Result<GoalProjection, StoreError> {
    let title = read_goal_title_conn(conn, &rec)?;
    let (owner_kind, owner_ref) = match rec.owner_kind.as_str() {
        "user" => (OwnerKind::User, rec.owner_user_id.unwrap_or_default()),
        "agent" => (
            OwnerKind::Agent,
            rec.owner_agent_id
                .map_or_else(String::new, |id| id.to_string()),
        ),
        other => {
            return Err(StoreError::InvariantViolation(format!(
                "owner_kind goal inconnu : '{other}'"
            )));
        }
    };
    Ok(GoalProjection {
        goal_id: rec.goal_id,
        project_id: rec.project_id,
        title,
        owner_kind,
        owner_ref,
        owner_epoch: rec.owner_epoch,
        completion_policy: map_completion_policy_to_domain(rec.completion_policy),
        state: parse_goal_state(&rec.state)?,
        definition_ref: rec.definition_ref,
        revision: rec.revision.as_u64(),
        created_at_ms: rec.created_at_ms.as_i64(),
    })
}

fn read_mission_meta_conn(
    conn: &Connection,
    rec: &MissionRecord,
) -> Result<(String, u64), StoreError> {
    let event_payload: Option<String> = conn
        .query_row(
            "SELECT payload_json
               FROM events
              WHERE aggregate_type = 'mission'
                AND aggregate_id = ?1
                AND event_type IN ('MissionAssigned', 'MissionRevised')
                AND json_extract(payload_json, '$.title') IS NOT NULL
              ORDER BY sequence DESC
              LIMIT 1",
            [rec.mission_id.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;
    let title = match event_payload {
        Some(s) => {
            let val = serde_json::from_str::<Value>(&s)?;
            val.get("title")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| rec.mission_id.to_string())
        }
        None => rec.mission_id.to_string(),
    };

    let active_epoch: Option<i64> = conn
        .query_row(
            "SELECT MAX(assignment_epoch) FROM mission_assignments
              WHERE mission_id = ?1 AND state = 'active'",
            [rec.mission_id.to_string()],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let epoch_i64: i64 = match active_epoch {
        Some(ep) => ep,
        None => conn
            .query_row(
                "SELECT COALESCE(MAX(assignment_epoch), 0) FROM mission_assignments
                  WHERE mission_id = ?1",
                [rec.mission_id.to_string()],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)?,
    };
    Ok((title, u64::try_from(epoch_i64).unwrap_or(0)))
}

fn project_mission(conn: &Connection, rec: MissionRecord) -> Result<MissionProjection, StoreError> {
    let (title, owner_epoch) = read_mission_meta_conn(conn, &rec)?;
    let (owner_kind, owner_ref) = match rec.owner_kind.as_str() {
        "user" => (OwnerKind::User, rec.owner_user_id.unwrap_or_default()),
        "agent" => (
            OwnerKind::Agent,
            rec.owner_agent_id
                .map_or_else(String::new, |id| id.to_string()),
        ),
        other => {
            return Err(StoreError::InvariantViolation(format!(
                "owner_kind mission inconnu : '{other}'"
            )));
        }
    };
    Ok(MissionProjection {
        mission_id: rec.mission_id,
        goal_id: rec.goal_id,
        project_id: rec.project_id,
        title,
        owner_kind,
        owner_ref,
        owner_epoch,
        completion_policy: map_completion_policy_to_domain(rec.completion_policy),
        leader_agent_id: rec.leader_agent_id,
        worktree_id: rec.worktree_id.map(|w| w.to_string()),
        state: parse_mission_state(&rec.state)?,
        revision: rec.revision.as_u64(),
    })
}

fn project_agent_summary(rec: &AgentSummaryRecord) -> Result<AgentSummaryItem, StoreError> {
    Ok(AgentSummaryItem {
        role_version_id: rec.role_version_id,
        governance: rec.governance.clone(),
        global_governance: rec.global_governance.clone(),
        agent_id: rec.agent_id,
        level: parse_agent_level(&rec.level)?,
        organization_parent_id: rec.organization_parent_id,
        project_id: rec.project_id,
        state: parse_agent_state(&rec.state)?,
        revision: rec.revision.as_u64(),
    })
}

fn project_dependency(rec: DependencyEdgeRecord) -> DependencyProjection {
    DependencyProjection {
        dependency_id: rec.dependency_id,
        project_id: rec.project_id,
        producer_mission_id: rec.producer_mission_id,
        consumer_mission_id: rec.consumer_mission_id,
        expected_resource_ref: rec.expected_resource_ref,
        condition: rec.condition,
        state: map_dependency_state_to_dto(rec.state),
        satisfied_evidence_id: rec.satisfied_evidence_id,
        revision: rec.revision.as_u64(),
        created_at_ms: rec.created_at_ms.as_i64(),
        updated_at_ms: rec.updated_at_ms.as_i64(),
    }
}

fn project_conversation_summary(rec: ConversationRecord) -> ConversationSummaryItem {
    ConversationSummaryItem {
        conversation_id: rec.conversation_id.to_string(),
        project_id: rec.project_id,
        mission_id: rec.mission_id,
        subject_kind: rec.subject_kind.as_str().to_owned(),
        subject_id: rec.subject_id,
        title: rec.title,
        last_message_preview: rec.last_message_preview,
        participants: rec.participants,
        state: rec.state,
        revision: rec.revision.as_u64(),
        created_at_ms: rec.created_at_ms.as_i64(),
        updated_at_ms: rec.updated_at_ms.as_i64(),
    }
}

fn project_message(rec: ConversationMessageRecord) -> ConversationMessageProjection {
    let attachments = rec
        .attachments
        .into_iter()
        .map(|att| {
            let (version, digest) = if att.version.is_some() || att.digest.is_some() {
                (att.version, att.digest)
            } else {
                let digest = att.label.parse::<Sha256Digest>().ok();
                let version = (digest.is_none() && !att.label.is_empty()).then_some(att.label);
                (version, digest)
            };
            TypedRef {
                kind: att.kind,
                id: att.target_ref,
                version,
                digest,
            }
        })
        .collect();
    ConversationMessageProjection {
        message_id: rec.message_id.to_string(),
        conversation_id: rec.conversation_id.to_string(),
        author: if rec.sender_principal_id.starts_with("agent:conversation:") {
            "assistant".into()
        } else {
            rec.sender_principal_id
        },
        recipient_agent_id: rec.recipient_agent_id,
        audience: map_message_audience_to_dto(rec.audience),
        body: rec.body_text,
        attachments,
        visible_to_n2: rec.visible_to_n2,
        needs_processing: rec.needs_processing,
        scheduled_invocation_id: rec.scheduled_invocation_id,
        command_receipt_id: rec.command_receipt_id,
        created_at_ms: rec.created_at_ms.as_i64(),
    }
}

fn project_decision(rec: DomainDecisionRecord) -> DecisionProjection {
    let title = rec
        .payload_json
        .get("title")
        .and_then(Value::as_str)
        .map_or_else(
            || format!("{} ({})", rec.decision_kind.as_str(), rec.subject_kind),
            ToOwned::to_owned,
        );
    let status = rec
        .payload_json
        .get("resulting_state")
        .and_then(Value::as_str)
        .map_or_else(|| String::from("recorded"), ToOwned::to_owned);
    DecisionProjection {
        decision_id: rec.decision_id.to_string(),
        decision_kind: rec.decision_kind.as_str().to_owned(),
        project_id: rec.project_id,
        subject_kind: rec.subject_kind,
        subject_id: rec.subject_id,
        title,
        verdict: rec.verdict,
        status,
        owner_epoch: rec.owner_epoch,
        reviewed_revision: rec.reviewed_revision.as_u64(),
        evidence_bundle_id: rec.evidence_bundle_id,
        reason: rec.reason,
        decided_by_principal_id: rec.decided_by_principal_id,
        command_receipt_id: rec.command_receipt_id,
        revision: 1,
        created_at_ms: rec.created_at_ms.as_i64(),
    }
}

fn project_guided_template(d: GuidedTemplateDescriptor) -> GuidedTemplateProjection {
    let mut prerequisites = Vec::new();
    if d.requires_repository {
        prerequisites.push(String::from("registered_repository"));
    }
    if d.requires_provider {
        prerequisites.push(String::from("active_provider_profile"));
    }
    if d.requires_browser_runtime {
        prerequisites.push(String::from("browser_runtime_prepared"));
    }
    let status = if d.missing_prerequisites.is_empty() {
        String::from("ready")
    } else {
        String::from("needs_prerequisites")
    };
    let mode = if d.workflow_ref.starts_with("workflow.") {
        String::from("dev_workflow")
    } else {
        match d.default_model_policy {
            GuidedModelPolicy::Forbidden => String::from("forbidden"),
            GuidedModelPolicy::AllowedBounded => String::from("supervised"),
        }
    };
    GuidedTemplateProjection {
        template_id: d.template_id,
        version: d.version,
        digest: d.digest,
        label: d.title,
        description: d.summary,
        mode,
        status,
        scope_kind: ScopeKind::Global,
        prerequisites,
        required_sources: Vec::new(),
        target_ref: Some(TypedRef {
            kind: String::from("workflow"),
            id: d.workflow_ref,
            version: None,
            digest: None,
        }),
        recommended: d.recommended,
    }
}

fn project_guided_draft(detail: GuidedSetupDraftDetail) -> GuidedSetupDraftProjection {
    let rec = detail.draft;
    let doc = detail.document;
    GuidedSetupDraftProjection {
        draft_id: rec.draft_id.to_string(),
        name: rec.name,
        project_id: rec.project_id,
        template_version_id: rec.template_version_id,
        content_hash: rec.content_hash,
        state: rec.state,
        revision: rec.revision.as_u64(),
        validation_receipt_id: rec.validation_receipt_id,
        preview_hash: rec.preview_hash,
        applied_receipt_id: rec.applied_receipt_id,
        created_by_actor: rec.created_by_actor,
        created_at_ms: rec.created_at_ms.as_i64(),
        saved_at_ms: rec.saved_at_ms.as_i64(),
        goal: Some(doc.goal_title),
        completion_criteria: Some(doc.goal_criteria),
        sources: Some(doc.sources),
        parameters: Some(doc.parameters),
        model_policy: Some(doc.model_policy.as_str().to_owned()),
        provider_profile_ref: doc.provider_profile_ref,
        budget_micros: doc.budget_limit_micros,
        policy_refs: Some(doc.policy_refs),
    }
}

fn project_guided_validation(rec: GuidedSetupValidationRecord) -> GuidedSetupValidationProjection {
    let diagnostics = rec
        .diagnostics
        .into_iter()
        .map(|d| DiagnosticItem {
            path: d.path,
            code: d.code,
            message: d.message,
            severity: match d.severity.as_str() {
                "error" => DiagnosticSeverity::Error,
                "warning" => DiagnosticSeverity::Warning,
                _ => DiagnosticSeverity::Info,
            },
            source_ref: None,
            suggestion: None,
        })
        .collect();
    GuidedSetupValidationProjection {
        validation_id: rec.validation_id.to_string(),
        draft_id: rec.draft_id.to_string(),
        draft_revision: rec.draft_revision.as_u64(),
        content_hash: rec.content_hash,
        template_version_id: rec.template_version_id,
        catalogue_digest: rec.catalogue_digest,
        status: map_validation_status_to_dto(rec.status),
        diagnostics,
        missing_prerequisites: rec.missing_prerequisites,
        preview_digest: rec.preview_digest,
        command_receipt_id: rec.command_receipt_id,
        validated_at_ms: rec.validated_at_ms.as_i64(),
    }
}

fn project_setup_preview(
    detail: &GuidedSetupDraftDetail,
    preview: SetupPreview,
) -> SetupPreviewProjection {
    let base_template = preview
        .template_version_id
        .split('@')
        .next()
        .unwrap_or(&preview.template_version_id)
        .to_owned();
    let source_mode = match preview.model_policy {
        GuidedModelPolicy::Forbidden => String::from("replay"),
        GuidedModelPolicy::AllowedBounded => String::from("supervised"),
    };
    let mut steps = preview.planned_creations;
    steps.extend(preview.post_apply_remaining_steps);
    SetupPreviewProjection {
        draft_id: preview.draft_id.to_string(),
        template_id: base_template,
        preview_digest: preview.preview_digest,
        source_mode,
        steps,
        owner_ref: detail.draft.created_by_actor.clone(),
        agents_required: false,
        selected_sources: preview.selected_sources,
        locality: None,
        estimated_budget_micros: detail.document.budget_limit_micros,
        potential_effects: Vec::new(),
        covered_permissions: detail.document.policy_refs.clone(),
        missing_permissions: preview.missing_prerequisites,
        input_refs: vec![
            TypedRef {
                kind: String::from("guided_setup_draft"),
                id: detail.draft.draft_id.to_string(),
                version: Some(detail.draft.revision.as_u64().to_string()),
                digest: Some(detail.draft.content_hash),
            },
            TypedRef {
                kind: String::from("guided_template"),
                id: preview.template_version_id,
                version: None,
                digest: None,
            },
        ],
        unknown_or_stale_items: Vec::new(),
    }
}

// ============================================================================
// Handlers des 20 Queries
// ============================================================================

async fn query_get_goal(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: GetGoalQuery = decode_query_payload(query)?;
    let store = Arc::clone(&state.store);
    let q_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let snap = run_blocking_query("GetGoal", move || {
        let proj = store
            .get_goal(args.goal_id)
            .map_err(|e| map_store_or_hidden(&e, None))?;
        ensure_entity_scope(allowed.as_ref(), q_proj, Some(proj.value.project_id), None)?;
        let dto = store
            .read_snapshot(|conn, _| project_goal(conn, proj.value))
            .map_err(|e| store_error_to_ipc_error(&e, None))?;
        Ok(SnapshotProjection {
            value: dto,
            cursor: proj.cursor,
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_list_goals(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: ListGoalsQuery = decode_query_payload(query)?;
    let (limit, offset) = parse_page_args(args.page_size, args.opaque_cursor.as_deref())?;
    let store = Arc::clone(&state.store);
    let filter_set = effective_project_filter(query.project_id, session.allowed_projects.as_ref());
    let state_filter = args.state.map(|s| s.to_string());
    let snap = run_blocking_query("ListGoals", move || {
        store
            .read_snapshot(|conn, _| {
                let cursor = read_watermark_in_conn(conn)?;
                let all_goals = read_all_goals_conn(conn, state_filter.as_deref())?;
                let mut filtered = Vec::new();
                for rec in all_goals {
                    if project_allowed(filter_set.as_ref(), Some(rec.project_id)) {
                        filtered.push(project_goal(conn, rec)?);
                    }
                }
                let (items, next_cursor) = paginate_items(filtered, limit, offset);
                Ok(SnapshotProjection {
                    value: ListGoalsResponse { items, next_cursor },
                    cursor,
                })
            })
            .map_err(|e| store_error_to_ipc_error(&e, None))
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

fn read_all_goals_conn(
    conn: &Connection,
    state_filter: Option<&str>,
) -> Result<Vec<GoalRecord>, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT goal_id, project_id, owner_kind, owner_user_id, owner_agent_id,
                    owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms
               FROM goals
              WHERE (?1 IS NULL OR state = ?1)
              ORDER BY created_at_ms DESC, goal_id ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([state_filter], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
            ))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut out = Vec::new();
    for item in rows {
        let (gid, pid, okind, ouser, oagent, oepoch, pol, st, def, rev, created) =
            item.map_err(StoreError::from_rusqlite)?;
        let cp = match pol.as_str() {
            "mechanical" => StoreCompletionPolicy::Mechanical,
            "human" => StoreCompletionPolicy::Human,
            "owner_agent" => StoreCompletionPolicy::OwnerAgent,
            other => {
                return Err(StoreError::InvariantViolation(format!(
                    "completion_policy goal inconnue : '{other}'"
                )));
            }
        };
        out.push(GoalRecord {
            goal_id: gid.parse()?,
            project_id: pid.parse()?,
            owner_kind: okind,
            owner_user_id: ouser,
            owner_agent_id: oagent.map(|s| s.parse()).transpose()?,
            owner_epoch: u64::try_from(oepoch).unwrap_or(0),
            completion_policy: cp,
            state: st,
            definition_ref: def,
            revision: Revision::new(u64::try_from(rev).unwrap_or(0)),
            created_at_ms: unleash_domain::TimestampMs::new(created),
        });
    }
    Ok(out)
}

async fn query_get_mission(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: GetMissionQuery = decode_query_payload(query)?;
    let store = Arc::clone(&state.store);
    let q_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let snap = run_blocking_query("GetMission", move || {
        let proj = store
            .get_mission(args.mission_id)
            .map_err(|e| map_store_or_hidden(&e, None))?;
        ensure_entity_scope(allowed.as_ref(), q_proj, Some(proj.value.project_id), None)?;
        let dto = store
            .read_snapshot(|conn, _| project_mission(conn, proj.value))
            .map_err(|e| store_error_to_ipc_error(&e, None))?;
        Ok(SnapshotProjection {
            value: dto,
            cursor: proj.cursor,
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_list_missions(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: ListMissionsQuery = decode_query_payload(query)?;
    let (limit, offset) = parse_page_args(args.page_size, args.opaque_cursor.as_deref())?;
    let store = Arc::clone(&state.store);
    let filter_set = effective_project_filter(query.project_id, session.allowed_projects.as_ref());
    let goal_str = args.goal_id.map(|g| g.to_string());
    let state_str = args.state.map(|s| s.to_string());
    let snap = run_blocking_query("ListMissions", move || {
        store
            .read_snapshot(|conn, _| {
                let cursor = read_watermark_in_conn(conn)?;
                let mut stmt = conn
                    .prepare(
                        "SELECT mission_id, goal_id, project_id, owner_kind, owner_user_id,
                                owner_agent_id, completion_policy, leader_agent_id, worktree_id, state, revision
                           FROM missions
                          WHERE (?1 IS NULL OR goal_id = ?1)
                            AND (?2 IS NULL OR state = ?2)
                          ORDER BY mission_id ASC",
                    )
                    .map_err(StoreError::from_rusqlite)?;
                let rows = stmt
                    .query_map(params![goal_str, state_str], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, Option<String>>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, Option<String>>(7)?,
                            r.get::<_, Option<String>>(8)?,
                            r.get::<_, String>(9)?,
                            r.get::<_, i64>(10)?,
                        ))
                    })
                    .map_err(StoreError::from_rusqlite)?;
                let mut filtered = Vec::new();
                for item in rows {
                    let (mid, gid, pid, okind, ouser, oagent, pol, leader, wt, st, rev) =
                        item.map_err(StoreError::from_rusqlite)?;
                    let proj_id: ProjectId = pid.parse()?;
                    if !project_allowed(filter_set.as_ref(), Some(proj_id)) {
                        continue;
                    }
                    let cp = match pol.as_str() {
                        "mechanical" => StoreCompletionPolicy::Mechanical,
                        "human" => StoreCompletionPolicy::Human,
                        "owner_agent" => StoreCompletionPolicy::OwnerAgent,
                        other => {
                            return Err(StoreError::InvariantViolation(format!(
                                "completion_policy mission inconnue : '{other}'"
                            )));
                        }
                    };
                    let rec = MissionRecord {
                        mission_id: mid.parse()?,
                        goal_id: gid.map(|s| s.parse()).transpose()?,
                        project_id: proj_id,
                        owner_kind: okind,
                        owner_user_id: ouser,
                        owner_agent_id: oagent.map(|s| s.parse()).transpose()?,
                        completion_policy: cp,
                        leader_agent_id: leader.map(|s| s.parse()).transpose()?,
                        worktree_id: wt.map(|s| s.parse()).transpose()?,
                        state: st,
                        revision: Revision::new(u64::try_from(rev).unwrap_or(0)),
                    };
                    filtered.push(project_mission(conn, rec)?);
                }
                let (items, next_cursor) = paginate_items(filtered, limit, offset);
                Ok(SnapshotProjection {
                    value: ListMissionsResponse { items, next_cursor },
                    cursor,
                })
            })
            .map_err(|e| store_error_to_ipc_error(&e, None))
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_list_agents(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: ListAgentsQuery = decode_query_payload(query)?;
    let (limit, offset) = parse_page_args(args.page_size, args.opaque_cursor.as_deref())?;
    let store = Arc::clone(&state.store);
    let filter_set = effective_project_filter(query.project_id, session.allowed_projects.as_ref());
    let state_str = args.state.map(|s| s.to_string());
    let level_str = args.level.map(|l| l.to_string());
    let snap = run_blocking_query("ListAgents", move || {
        if let Some(ref set) = filter_set
            && set.len() == 1
            && let Some(&only_proj) = set.iter().next()
        {
            let page = store
                .list_agents(StoreListAgentsQuery {
                    project_id: Some(only_proj),
                    level: level_str,
                    state: state_str,
                    limit: Some(limit),
                    offset: Some(offset),
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            let mut items = Vec::with_capacity(page.value.items.len());
            for rec in page.value.items {
                items.push(
                    project_agent_summary(&rec).map_err(|e| store_error_to_ipc_error(&e, None))?,
                );
            }
            let next_cursor = page.value.next_offset.map(|n| format!("p_{n}"));
            return Ok(SnapshotProjection {
                value: ListAgentsResponse { items, next_cursor },
                cursor: page.cursor,
            });
        }
        store
            .read_snapshot(|conn, _| {
                let cursor = read_watermark_in_conn(conn)?;
                let mut stmt = conn
                    .prepare(
                        "SELECT a.agent_id, a.level, a.organization_parent_id, a.created_by_agent_id,
                                a.project_id, a.state, a.revision, s.session_id
                           FROM agents a
                           LEFT JOIN sessions s ON s.agent_id = a.agent_id AND s.state = 'open'
                          WHERE (?1 IS NULL OR a.level = ?1)
                            AND (?2 IS NULL OR a.state = ?2)
                          ORDER BY a.level DESC, a.agent_id ASC",
                    )
                    .map_err(StoreError::from_rusqlite)?;
                let rows = stmt
                    .query_map(params![level_str, state_str], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, i64>(6)?,
                            r.get::<_, Option<String>>(7)?,
                        ))
                    })
                    .map_err(StoreError::from_rusqlite)?;
                let mut filtered = Vec::new();
                for item in rows {
                    let (aid, lvl, par, cre, proj, st, rev, sess) =
                        item.map_err(StoreError::from_rusqlite)?;
                    let proj_opt: Option<ProjectId> = proj.map(|s| s.parse()).transpose()?;
                    if !project_allowed(filter_set.as_ref(), proj_opt) {
                        continue;
                    }
                    let agent_id = aid.parse()?;
                    let (governance, global_governance) = unleash_store::agent_governance::read_agent_governance(conn, agent_id, proj_opt)?;
                    let role_version_id = unleash_store::agent_role_projection::read_agent_role_version(conn, agent_id, proj_opt)?;
                    filtered.push(project_agent_summary(&AgentSummaryRecord {
                        role_version_id,
                        governance,
                        global_governance,
                        agent_id,
                        level: lvl,
                        organization_parent_id: par.map(|s| s.parse()).transpose()?,
                        created_by_agent_id: cre.map(|s| s.parse()).transpose()?,
                        project_id: proj_opt,
                        state: st,
                        revision: Revision::new(u64::try_from(rev).unwrap_or(0)),
                        open_session_id: sess,
                    })?);
                }
                let (items, next_cursor) = paginate_items(filtered, limit, offset);
                Ok(SnapshotProjection {
                    value: ListAgentsResponse { items, next_cursor },
                    cursor,
                })
            })
            .map_err(|e| store_error_to_ipc_error(&e, None))
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_list_invocations(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: ListInvocationsQuery = decode_query_payload(query)?;
    let (limit, offset) = parse_page_args(args.page_size, args.opaque_cursor.as_deref())?;
    let store = Arc::clone(&state.store);
    let filter_set = effective_project_filter(query.project_id, session.allowed_projects.as_ref());
    let agent_str = args.agent_id.map(|id| id.to_string());
    let mission_str = args.mission_id.map(|id| id.to_string());
    let run_str = args.run_id.map(|id| id.to_string());
    let state_str = args.state.map(|s| s.to_string());
    let snap = run_blocking_query("ListInvocations", move || {
        store
            .read_snapshot(|conn, _| {
                let cursor = read_watermark_in_conn(conn)?;
                let mut stmt = conn
                    .prepare(
                        "SELECT i.invocation_id, i.agent_id, i.session_id, a.project_id,
                                i.task_id, i.run_id, i.step_id, i.state, i.wait_reason,
                                i.revision, i.created_at_ms,
                                COALESCE((SELECT MAX(ordinal) FROM invocation_attempts t WHERE t.invocation_id = i.invocation_id), 0)
                           FROM invocations i
                           JOIN agents a ON a.agent_id = i.agent_id
                           LEFT JOIN workflow_runs wr ON wr.run_id = i.run_id
                           LEFT JOIN tasks tk ON tk.task_id = i.task_id
                          WHERE (?1 IS NULL OR i.agent_id = ?1)
                            AND (?2 IS NULL OR COALESCE(wr.mission_id, tk.mission_id) = ?2)
                            AND (?3 IS NULL OR i.run_id = ?3)
                            AND (?4 IS NULL OR i.state = ?4)
                          ORDER BY i.created_at_ms DESC, i.invocation_id ASC",
                    )
                    .map_err(StoreError::from_rusqlite)?;
                let rows = stmt
                    .query_map(params![agent_str, mission_str, run_str, state_str], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, Option<String>>(5)?,
                            r.get::<_, Option<String>>(6)?,
                            r.get::<_, String>(7)?,
                            r.get::<_, Option<String>>(8)?,
                            r.get::<_, i64>(9)?,
                            r.get::<_, i64>(10)?,
                            r.get::<_, i64>(11)?,
                        ))
                    })
                    .map_err(StoreError::from_rusqlite)?;
                let mut filtered = Vec::new();
                for item in rows {
                    let (
                        iid,
                        aid,
                        sess_id,
                        pid,
                        tid,
                        rid,
                        step_ref,
                        st,
                        wr,
                        rev,
                        created,
                        attempt,
                    ) = item.map_err(StoreError::from_rusqlite)?;
                    let proj_opt: Option<ProjectId> = pid.map(|s| s.parse()).transpose()?;
                    if !project_allowed(filter_set.as_ref(), proj_opt) {
                        continue;
                    }
                    filtered.push(InvocationListItem {
                        invocation_id: iid.parse()?,
                        agent_id: aid.parse()?,
                        session_id: sess_id.parse()?,
                        task_id: tid.map(|s| s.parse::<TaskId>()).transpose()?,
                        run_id: rid.map(|s| s.parse::<RunId>()).transpose()?,
                        step_id: step_ref.map(|s| s.parse::<StepId>()).transpose()?,
                        attempt: u32::try_from(attempt).unwrap_or(0),
                        state: parse_invocation_state(&st)?,
                        wait_reason: wr.as_deref().map(parse_wait_reason).transpose()?,
                        revision: u64::try_from(rev).unwrap_or(0),
                        created_at_ms: created,
                    });
                }
                let (items, next_cursor) = paginate_items(filtered, limit, offset);
                Ok(SnapshotProjection {
                    value: ListInvocationsResponse { items, next_cursor },
                    cursor,
                })
            })
            .map_err(|e| store_error_to_ipc_error(&e, None))
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

struct InvocationManifestRow {
    manifest_id: String,
    model_call_id: String,
    invocation_id: Option<String>,
    manifest_kind: String,
    ordinal: i64,
    context_manifest_id: Option<String>,
    provider_id: String,
    resolved_model_id: String,
    capabilities_hash: String,
    allowed_model_policy_hash: String,
    request_payload_hash: String,
    usage_object_hash: Option<String>,
    result_object_hash: Option<String>,
    content_object_hash: String,
    created_at_ms: i64,
    project_id: Option<String>,
}

async fn query_invocation_manifest(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: GetInvocationManifestQuery = decode_query_payload(query)?;
    if args.invocation_id.is_none()
        && args
            .model_call_id
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        && args.manifest_id.is_none()
    {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let q_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let snap = run_blocking_query("GetInvocationManifest", move || {
        fetch_invocation_manifest_snapshot(&store, &args, allowed.as_ref(), q_proj)
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

fn fetch_invocation_manifest_snapshot(
    store: &UnleashStore,
    args: &GetInvocationManifestQuery,
    allowed: Option<&HashSet<ProjectId>>,
    q_proj: Option<ProjectId>,
) -> Result<SnapshotProjection<InvocationManifestProjection>, IpcError> {
    let (cursor, row_opt) = store
        .read_snapshot(|conn, _| {
            let cursor = read_watermark_in_conn(conn)?;
            let man_str = args.manifest_id.map(|id| id.to_string());
            let inv_str = args.invocation_id.map(|id| id.to_string());
            let row = conn
                .query_row(
                    "SELECT mcm.manifest_id, mcm.model_call_id, mc.invocation_id,
                            mcm.manifest_kind, mcm.ordinal, mcm.context_manifest_id,
                            mcm.provider_id, mcm.resolved_model_id, mcm.capabilities_hash,
                            mcm.allowed_model_policy_hash, mcm.request_payload_hash,
                            mcm.usage_object_hash, mcm.result_object_hash,
                            mcm.content_object_hash, mcm.created_at_ms, a.project_id
                       FROM model_call_manifests mcm
                       JOIN model_calls mc ON mc.model_call_id = mcm.model_call_id
                       LEFT JOIN invocations i ON i.invocation_id = mc.invocation_id
                       LEFT JOIN agents a ON a.agent_id = i.agent_id
                      WHERE (?1 IS NULL OR mcm.manifest_id = ?1)
                        AND (?2 IS NULL OR mcm.model_call_id = ?2)
                        AND (?3 IS NULL OR mc.invocation_id = ?3)
                      ORDER BY mcm.created_at_ms DESC, mcm.ordinal DESC
                      LIMIT 1",
                    params![man_str, args.model_call_id.as_deref(), inv_str],
                    |r| {
                        Ok(InvocationManifestRow {
                            manifest_id: r.get(0)?,
                            model_call_id: r.get(1)?,
                            invocation_id: r.get(2)?,
                            manifest_kind: r.get(3)?,
                            ordinal: r.get(4)?,
                            context_manifest_id: r.get(5)?,
                            provider_id: r.get(6)?,
                            resolved_model_id: r.get(7)?,
                            capabilities_hash: r.get(8)?,
                            allowed_model_policy_hash: r.get(9)?,
                            request_payload_hash: r.get(10)?,
                            usage_object_hash: r.get(11)?,
                            result_object_hash: r.get(12)?,
                            content_object_hash: r.get(13)?,
                            created_at_ms: r.get(14)?,
                            project_id: r.get(15)?,
                        })
                    },
                )
                .optional()
                .map_err(StoreError::from_rusqlite)?;
            Ok((cursor, row))
        })
        .map_err(|e| store_error_to_ipc_error(&e, None))?;

    let Some(row) = row_opt else {
        return Err(hidden_or_not_found(None));
    };
    let ent_proj = row
        .project_id
        .map(|s| s.parse::<ProjectId>())
        .transpose()
        .map_err(|e| store_error_to_ipc_error(&e.into(), None))?;
    ensure_entity_scope(allowed, q_proj, ent_proj, None)?;
    Ok(SnapshotProjection {
        value: InvocationManifestProjection {
            manifest_id: row.manifest_id,
            model_call_id: row.model_call_id,
            invocation_id: row.invocation_id,
            manifest_kind: row.manifest_kind,
            ordinal: u32::try_from(row.ordinal).unwrap_or(1),
            context_manifest_id: row.context_manifest_id,
            provider_id: row.provider_id,
            resolved_model_id: row.resolved_model_id,
            capabilities_hash: row.capabilities_hash,
            allowed_model_policy_hash: row.allowed_model_policy_hash,
            request_payload_hash: row.request_payload_hash,
            usage_object_hash: row.usage_object_hash,
            result_object_hash: row.result_object_hash,
            content_object_hash: row.content_object_hash,
            created_at_ms: row.created_at_ms,
        },
        cursor,
    })
}

async fn query_list_assignments(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: ListAssignmentsQuery = decode_query_payload(query)?;
    let (limit, offset) = parse_page_args(args.page_size, args.opaque_cursor.as_deref())?;
    let state_filter = match args.state.as_deref() {
        None => None,
        Some("active") => Some(StoreConnectorAssignmentState::Active),
        Some("removed") => Some(StoreConnectorAssignmentState::Removed),
        Some("access_revoked") => Some(StoreConnectorAssignmentState::AccessRevoked),
        Some(_) => return Err(invalid_projection()),
    };
    let owner_type = args
        .owner_type
        .map(map_connector_owner_to_store)
        .transpose()?;
    let filter_set = effective_project_filter(query.project_id, session.allowed_projects.as_ref());
    let store = Arc::clone(&state.store);
    let snap = run_blocking_query("ListAssignments", move || {
        if filter_set.is_none() {
            let page = store
                .list_assignments(StoreListAssignmentsQuery {
                    connector_account_id: args.connector_account_id,
                    owner_type,
                    owner_id: args.owner_id,
                    state: state_filter,
                    target_kind: None,
                    limit: Some(limit),
                    opaque_cursor: (offset > 0).then(|| format!("p_{offset}")),
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            let items = store
                .read_snapshot(|conn, _| map_assignments_to_dto_conn(conn, page.items))
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            return Ok(SnapshotProjection {
                value: ListAssignmentsResponse {
                    items,
                    next_cursor: page.opaque_next_cursor,
                },
                cursor: page.watermark,
            });
        }

        // Quand un filtrage projet est actif, lire avant pagination pour préserver page_size exacte.
        let mut all_matching = Vec::new();
        let mut cursor_opt: Option<String> = None;
        let cursor = loop {
            let page = store
                .list_assignments(StoreListAssignmentsQuery {
                    connector_account_id: args.connector_account_id.clone(),
                    owner_type,
                    owner_id: args.owner_id.clone(),
                    state: state_filter,
                    target_kind: None,
                    limit: Some(MAX_PAGE_SIZE),
                    opaque_cursor: cursor_opt.clone(),
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            let page_watermark = page.watermark;
            let next = page.opaque_next_cursor;
            let batch_filtered = store
                .read_snapshot(|conn, _| {
                    let mut out = Vec::new();
                    for rec in page.items {
                        let owner_proj =
                            resolve_assignment_project_conn(conn, rec.owner_type, &rec.owner_id)?;
                        if project_allowed(filter_set.as_ref(), owner_proj) {
                            out.push(rec);
                        }
                    }
                    map_assignments_to_dto_conn(conn, out)
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            all_matching.extend(batch_filtered);
            match next {
                Some(c) => cursor_opt = Some(c),
                None => break page_watermark,
            }
        };
        let (items, next_cursor) = paginate_items(all_matching, limit, offset);
        Ok(SnapshotProjection {
            value: ListAssignmentsResponse { items, next_cursor },
            cursor,
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

fn map_assignments_to_dto_conn(
    conn: &Connection,
    records: Vec<StoreConnectorAssignmentRecord>,
) -> Result<Vec<ConnectorAssignmentProjection>, StoreError> {
    let mut out = Vec::with_capacity(records.len());
    for rec in records {
        let root = match rec.target_kind {
            StoreConnectorTargetKind::DocumentScope => rec
                .scope_descriptor
                .as_ref()
                .and_then(|v| v.get("root"))
                .and_then(Value::as_str)
                .map_or_else(|| String::from("/"), ToOwned::to_owned),
            StoreConnectorTargetKind::Resource => {
                if let Some(ref res_id) = rec.resource_id {
                    conn.query_row(
                        "SELECT title FROM connector_resources WHERE resource_id = ?1",
                        [res_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(StoreError::from_rusqlite)?
                    .unwrap_or_else(|| res_id.clone())
                } else {
                    String::from("/")
                }
            }
        };
        let target_kind = rec.target_kind.as_str().to_owned();
        let state = rec.state.as_str().to_owned();
        out.push(ConnectorAssignmentProjection {
            assignment_id: rec.assignment_id,
            connector_account_id: rec.connector_account_id,
            target_kind,
            resource_id: rec.resource_id,
            root,
            scope_descriptor: rec.scope_descriptor,
            owner_type: map_connector_owner_to_dto(rec.owner_type),
            owner_id: rec.owner_id,
            access_mode: map_access_mode_to_dto(rec.access_mode),
            revision_policy: map_revision_policy_to_dto(rec.revision_policy),
            pinned_snapshot_id: rec.pinned_snapshot_id,
            state,
            revision: rec.revision.as_u64(),
            created_at_ms: rec.created_at_ms.as_i64(),
            updated_at_ms: rec.updated_at_ms.as_i64(),
        });
    }
    Ok(out)
}

fn resolve_assignment_project_conn(
    conn: &Connection,
    owner_type: StoreConnectorOwnerType,
    owner_id: &str,
) -> Result<Option<ProjectId>, StoreError> {
    let raw: Option<String> = match owner_type {
        StoreConnectorOwnerType::Project => return Ok(owner_id.parse::<ProjectId>().ok()),
        StoreConnectorOwnerType::Mission => conn
            .query_row(
                "SELECT project_id FROM missions WHERE mission_id = ?1",
                [owner_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)?,
        StoreConnectorOwnerType::Agent => conn
            .query_row(
                "SELECT project_id FROM agents WHERE agent_id = ?1",
                [owner_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)?
            .flatten(),
        StoreConnectorOwnerType::Run => conn
            .query_row(
                "SELECT m.project_id FROM workflow_runs wr
                   JOIN missions m ON m.mission_id = wr.mission_id
                  WHERE wr.run_id = ?1",
                [owner_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)?,
        StoreConnectorOwnerType::Workflow => conn
            .query_row(
                "SELECT project_id FROM workflow_drafts WHERE draft_id = ?1",
                [owner_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)?,
        StoreConnectorOwnerType::Role | StoreConnectorOwnerType::Skill => conn
            .query_row(
                "SELECT scope_owner_key FROM registry_versions
                  WHERE registry_version_id = ?1 AND scope_kind = 'project'
                  LIMIT 1",
                [owner_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)?,
    };
    Ok(raw.and_then(|s| s.parse::<ProjectId>().ok()))
}

async fn query_get_dependency(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: GetDependencyQuery = decode_query_payload(query)?;
    let store = Arc::clone(&state.store);
    let q_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let snap = run_blocking_query("GetDependency", move || {
        let dep = store
            .get_dependency(&args.dependency_id)
            .map_err(|e| map_store_or_hidden(&e, None))?;
        ensure_entity_scope(allowed.as_ref(), q_proj, Some(dep.project_id), None)?;
        let cursor = store
            .read_snapshot(|conn, _| read_watermark_in_conn(conn))
            .map_err(|e| store_error_to_ipc_error(&e, None))?;
        Ok(SnapshotProjection {
            value: project_dependency(dep),
            cursor,
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_list_dependencies(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: ListDependenciesQuery = decode_query_payload(query)?;
    let (limit, offset) = parse_page_args(args.page_size, args.opaque_cursor.as_deref())?;
    let store = Arc::clone(&state.store);
    let filter_set = effective_project_filter(query.project_id, session.allowed_projects.as_ref());
    let state_filter = args.state.map(map_dependency_state_to_store).transpose()?;
    let snap = run_blocking_query("ListDependencies", move || {
        if let Some(ref set) = filter_set
            && set.len() == 1
            && let Some(&only_proj) = set.iter().next()
        {
            let page = store
                .list_dependencies(StoreListDependenciesQuery {
                    project_id: only_proj,
                    producer_mission_id: args.producer_mission_id,
                    consumer_mission_id: args.consumer_mission_id,
                    state: state_filter,
                    limit: Some(limit),
                    opaque_cursor: (offset > 0).then(|| format!("p_{offset}")),
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            return Ok(SnapshotProjection {
                value: ListDependenciesResponse {
                    items: page.items.into_iter().map(project_dependency).collect(),
                    next_cursor: page.opaque_next_cursor,
                },
                cursor: page.watermark,
            });
        }
        list_dependencies_filtered_snapshot(
            &store,
            &args,
            state_filter,
            filter_set.as_ref(),
            limit,
            offset,
        )
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

fn list_dependencies_filtered_snapshot(
    store: &UnleashStore,
    args: &ListDependenciesQuery,
    state_filter: Option<DependencyEdgeState>,
    filter_set: Option<&HashSet<ProjectId>>,
    limit: u32,
    offset: u32,
) -> Result<SnapshotProjection<ListDependenciesResponse>, IpcError> {
    let prod_str = args.producer_mission_id.map(|m| m.to_string());
    let cons_str = args.consumer_mission_id.map(|m| m.to_string());
    let st_str = state_filter.map(|s| s.as_str().to_owned());
    store
        .read_snapshot(|conn, _| {
            let cursor = read_watermark_in_conn(conn)?;
            let mut stmt = conn
                .prepare(
                    "SELECT dependency_id, project_id, producer_mission_id, consumer_mission_id,
                            expected_resource_ref, condition_json, state, satisfied_evidence_id,
                            revision, created_at_ms, updated_at_ms
                       FROM dependency_edges
                      WHERE (?1 IS NULL OR producer_mission_id = ?1)
                        AND (?2 IS NULL OR consumer_mission_id = ?2)
                        AND (?3 IS NULL OR state = ?3)
                      ORDER BY created_at_ms ASC, dependency_id ASC",
                )
                .map_err(StoreError::from_rusqlite)?;
            let rows = stmt
                .query_map(params![prod_str, cons_str, st_str], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, Option<String>>(7)?,
                        r.get::<_, i64>(8)?,
                        r.get::<_, i64>(9)?,
                        r.get::<_, i64>(10)?,
                    ))
                })
                .map_err(StoreError::from_rusqlite)?;
            let mut filtered = Vec::new();
            for item in rows {
                let (did, pid, prod, cons, eres, cond_json, st, ev, rev, created, updated) =
                    item.map_err(StoreError::from_rusqlite)?;
                let proj_id: ProjectId = pid.parse()?;
                if !project_allowed(filter_set, Some(proj_id)) {
                    continue;
                }
                let dep_state = match st.as_str() {
                    "pending" => DependencyState::Pending,
                    "satisfied" => DependencyState::Satisfied,
                    "blocked" => DependencyState::Blocked,
                    "cancelled" => DependencyState::Cancelled,
                    other => {
                        return Err(StoreError::StorageCorrupt(format!(
                            "dependency_edges.state inconnu : {other}"
                        )));
                    }
                };
                filtered.push(DependencyProjection {
                    dependency_id: did,
                    project_id: proj_id,
                    producer_mission_id: prod.parse()?,
                    consumer_mission_id: cons.parse()?,
                    expected_resource_ref: eres,
                    condition: serde_json::from_str(&cond_json)?,
                    state: dep_state,
                    satisfied_evidence_id: ev.map(|s| s.parse()).transpose()?,
                    revision: u64::try_from(rev).unwrap_or(0),
                    created_at_ms: created,
                    updated_at_ms: updated,
                });
            }
            let (items, next_cursor) = paginate_items(filtered, limit, offset);
            Ok(SnapshotProjection {
                value: ListDependenciesResponse { items, next_cursor },
                cursor,
            })
        })
        .map_err(|e| store_error_to_ipc_error(&e, None))
}

async fn query_get_conversation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: GetConversationQuery = decode_query_payload(query)?;
    let (limit, offset) = parse_page_args(args.page_size, args.opaque_cursor.as_deref())?;
    let conv_id = parse_uuid_arg(&args.conversation_id, "conversation_id", None)?;
    let store = Arc::clone(&state.store);
    let q_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let snap = run_blocking_query("GetConversation", move || {
        let proj: SnapshotProjection<ConversationDetail> = store
            .get_conversation(StoreGetConversationQuery {
                conversation_id: conv_id,
                limit: Some(limit),
                offset: Some(offset),
            })
            .map_err(|e| map_store_or_hidden(&e, None))?;
        ensure_entity_scope(
            allowed.as_ref(),
            q_proj,
            proj.value.conversation.project_id,
            None,
        )?;
        let next_cursor = proj.value.next_offset.map(|n| format!("p_{n}"));
        let detail = ConversationDetailResponse {
            conversation: project_conversation_summary(proj.value.conversation),
            messages: proj
                .value
                .messages
                .into_iter()
                .map(project_message)
                .collect(),
            next_cursor,
            assistant_turns: proj.value.assistant_turns,
        };
        Ok(SnapshotProjection {
            value: detail,
            cursor: proj.cursor,
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_list_conversations(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: ListConversationsQuery = decode_query_payload(query)?;
    let (limit, offset) = parse_page_args(args.page_size, args.opaque_cursor.as_deref())?;
    if let Some(ref st) = args.state
        && !matches!(st.as_str(), "open" | "archived")
    {
        return Err(invalid_projection());
    }
    let store = Arc::clone(&state.store);
    let filter_set = effective_project_filter(query.project_id, session.allowed_projects.as_ref());
    let snap = run_blocking_query("ListConversations", move || {
        if let Some(ref set) = filter_set
            && set.len() == 1
            && let Some(&only_proj) = set.iter().next()
        {
            let proj = store
                .list_conversations(StoreListConversationsQuery {
                    project_id: Some(only_proj),
                    mission_id: args.mission_id,
                    subject_kind: None,
                    state: args.state,
                    limit: Some(limit),
                    offset: Some(offset),
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            return Ok(SnapshotProjection {
                value: ListConversationsResponse {
                    items: proj
                        .value
                        .items
                        .into_iter()
                        .map(project_conversation_summary)
                        .collect(),
                    next_cursor: proj.value.next_offset.map(|n| format!("p_{n}")),
                },
                cursor: proj.cursor,
            });
        }
        let mut all = Vec::new();
        let mut next_off = Some(0_u32);
        let mut cursor = None;
        while let Some(cur_off) = next_off {
            let proj = store
                .list_conversations(StoreListConversationsQuery {
                    project_id: None,
                    mission_id: args.mission_id,
                    subject_kind: None,
                    state: args.state.clone(),
                    limit: Some(MAX_PAGE_SIZE),
                    offset: Some(cur_off),
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            cursor = Some(proj.cursor);
            for c in proj.value.items {
                if project_allowed(filter_set.as_ref(), c.project_id) {
                    all.push(project_conversation_summary(c));
                }
            }
            next_off = proj.value.next_offset;
        }
        let (items, next_cursor) = paginate_items(all, limit, offset);
        Ok(SnapshotProjection {
            value: ListConversationsResponse { items, next_cursor },
            cursor: cursor.unwrap_or_else(zero_cursor),
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_get_message(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: GetMessageQuery = decode_query_payload(query)?;
    let msg_id = parse_uuid_arg(&args.message_id, "message_id", None)?;
    let expected_conv_id = args
        .conversation_id
        .as_deref()
        .map(|s| parse_uuid_arg(s, "conversation_id", None))
        .transpose()?;
    let store = Arc::clone(&state.store);
    let q_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let snap = run_blocking_query("GetMessage", move || {
        let msg_proj = store
            .get_message(msg_id)
            .map_err(|e| map_store_or_hidden(&e, None))?;
        let conv = store
            .get_conversation(StoreGetConversationQuery {
                conversation_id: msg_proj.value.conversation_id,
                limit: Some(1),
                offset: Some(0),
            })
            .map_err(|e| map_store_or_hidden(&e, None))?;
        ensure_entity_scope(
            allowed.as_ref(),
            q_proj,
            conv.value.conversation.project_id,
            None,
        )?;
        if let Some(cid) = expected_conv_id
            && msg_proj.value.conversation_id != cid
        {
            return Err(hidden_or_not_found(None));
        }
        Ok(SnapshotProjection {
            value: project_message(msg_proj.value),
            cursor: msg_proj.cursor,
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_search_conversations(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: SearchConversationsQuery = decode_query_payload(query)?;
    let (limit, offset) = parse_page_args(args.page_size, args.opaque_cursor.as_deref())?;
    let term = args.query.unwrap_or_default();
    let store = Arc::clone(&state.store);
    let filter_set = effective_project_filter(query.project_id, session.allowed_projects.as_ref());
    let snap = run_blocking_query("SearchConversations", move || {
        let single_proj = filter_set
            .as_ref()
            .and_then(|s| (s.len() == 1).then(|| s.iter().next().copied()).flatten());
        let mut all_hits = Vec::new();
        let mut next_off = Some(if single_proj.is_some() || filter_set.is_none() {
            offset
        } else {
            0
        });
        let page_lim = if single_proj.is_some() || filter_set.is_none() {
            limit
        } else {
            MAX_PAGE_SIZE
        };
        let mut cursor = None;
        let mut direct_next = None;
        while let Some(cur_off) = next_off {
            let proj = store
                .search_conversations(StoreSearchConversationsQuery {
                    term: term.clone(),
                    project_id: single_proj,
                    mission_id: args.mission_id,
                    limit: Some(page_lim),
                    offset: Some(cur_off),
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            cursor = Some(proj.cursor);
            for hit in proj.value.hits {
                if project_allowed(filter_set.as_ref(), hit.conversation.project_id) {
                    all_hits.push(hit);
                }
            }
            if single_proj.is_some() || filter_set.is_none() {
                direct_next = proj.value.next_offset.map(|n| format!("p_{n}"));
                break;
            }
            next_off = proj.value.next_offset;
        }
        let (hits_page, next_cursor) = if single_proj.is_some() || filter_set.is_none() {
            (all_hits, direct_next)
        } else {
            paginate_items(all_hits, limit, offset)
        };
        let mut seen_convs = HashSet::new();
        let mut items = Vec::new();
        let mut matching_messages = Vec::new();
        for hit in hits_page {
            if seen_convs.insert(hit.conversation.conversation_id) {
                items.push(project_conversation_summary(hit.conversation));
            }
            if let Some(msg) = hit.matched_message {
                matching_messages.push(project_message(msg));
            }
        }
        Ok(SnapshotProjection {
            value: SearchConversationsResponse {
                items,
                matching_messages,
                next_cursor,
            },
            cursor: cursor.unwrap_or_else(zero_cursor),
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_get_decision(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: GetDecisionQuery = decode_query_payload(query)?;
    let dec_id = parse_uuid_arg(&args.decision_id, "decision_id", None)?;
    let store = Arc::clone(&state.store);
    let q_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let snap = run_blocking_query("GetDecision", move || {
        let proj = store
            .get_decision(dec_id)
            .map_err(|e| map_store_or_hidden(&e, None))?;
        ensure_entity_scope(allowed.as_ref(), q_proj, proj.value.project_id, None)?;
        Ok(SnapshotProjection {
            value: project_decision(proj.value),
            cursor: proj.cursor,
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_list_decisions(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: ListDecisionsQuery = decode_query_payload(query)?;
    let (limit, offset) = parse_page_args(args.page_size, args.opaque_cursor.as_deref())?;
    let kind_filter = match args.decision_kind.as_deref() {
        None => None,
        Some("goal_decision") => Some(DomainDecisionKind::GoalDecision),
        Some("mission_decision") => Some(DomainDecisionKind::MissionDecision),
        Some("accept_step") => Some(DomainDecisionKind::AcceptStep),
        Some("request_correction") => Some(DomainDecisionKind::RequestCorrection),
        Some("declassification") => Some(DomainDecisionKind::Declassification),
        Some(_) => return Err(invalid_projection()),
    };
    let store = Arc::clone(&state.store);
    let filter_set = effective_project_filter(query.project_id, session.allowed_projects.as_ref());
    let snap = run_blocking_query("ListDecisions", move || {
        if let Some(ref set) = filter_set
            && set.len() == 1
            && let Some(&only_proj) = set.iter().next()
        {
            let proj = store
                .list_decisions(StoreListDecisionsQuery {
                    project_id: Some(only_proj),
                    decision_kind: kind_filter,
                    subject_kind: args.subject_kind,
                    subject_id: args.subject_id,
                    verdict: None,
                    limit: Some(limit),
                    offset: Some(offset),
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            return Ok(SnapshotProjection {
                value: ListDecisionsResponse {
                    items: proj.value.items.into_iter().map(project_decision).collect(),
                    next_cursor: proj.value.next_offset.map(|n| format!("p_{n}")),
                },
                cursor: proj.cursor,
            });
        }
        let mut all = Vec::new();
        let mut next_off = Some(0_u32);
        let mut cursor = None;
        while let Some(cur_off) = next_off {
            let proj = store
                .list_decisions(StoreListDecisionsQuery {
                    project_id: None,
                    decision_kind: kind_filter,
                    subject_kind: args.subject_kind.clone(),
                    subject_id: args.subject_id.clone(),
                    verdict: None,
                    limit: Some(MAX_PAGE_SIZE),
                    offset: Some(cur_off),
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            cursor = Some(proj.cursor);
            for dec in proj.value.items {
                if project_allowed(filter_set.as_ref(), dec.project_id) {
                    all.push(project_decision(dec));
                }
            }
            next_off = proj.value.next_offset;
        }
        let (items, next_cursor) = paginate_items(all, limit, offset);
        Ok(SnapshotProjection {
            value: ListDecisionsResponse { items, next_cursor },
            cursor: cursor.unwrap_or_else(zero_cursor),
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_list_guided_templates(
    state: &Arc<DaemonRuntimeState>,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: ListGuidedTemplatesQuery = decode_query_payload(query)?;
    let (limit, offset) = parse_page_args(args.page_size, args.opaque_cursor.as_deref())?;
    let store = Arc::clone(&state.store);
    let snap = run_blocking_query("ListGuidedTemplates", move || {
        if let Some(sk) = args.scope_kind
            && sk != ScopeKind::Global
        {
            let cursor = store
                .read_snapshot(|conn, _| read_watermark_in_conn(conn))
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            return Ok(SnapshotProjection {
                value: ListGuidedTemplatesResponse {
                    items: Vec::new(),
                    next_cursor: None,
                },
                cursor,
            });
        }
        let page = store
            .list_guided_templates(StoreListGuidedTemplatesQuery {
                model_policy: None,
                limit: Some(limit),
                offset: Some(offset),
            })
            .map_err(|e| store_error_to_ipc_error(&e, None))?;
        Ok(SnapshotProjection {
            value: ListGuidedTemplatesResponse {
                items: page
                    .value
                    .items
                    .into_iter()
                    .map(project_guided_template)
                    .collect(),
                next_cursor: page.value.next_offset.map(|n| format!("p_{n}")),
            },
            cursor: page.cursor,
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_get_guided_setup_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: GetGuidedSetupDraftQuery = decode_query_payload(query)?;
    let draft_id: DraftId = args.draft_id.parse().map_err(|_| invalid_projection())?;
    let store = Arc::clone(&state.store);
    let q_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let snap = run_blocking_query("GetGuidedSetupDraft", move || {
        let proj = store
            .get_guided_setup_draft(draft_id)
            .map_err(|e| map_store_or_hidden(&e, None))?;
        ensure_entity_scope(allowed.as_ref(), q_proj, proj.value.draft.project_id, None)?;
        if let Some(req_rev) = args.revision
            && proj.value.draft.revision.as_u64() != req_rev
        {
            return Err(store_error_to_ipc_error(
                &StoreError::RevisionConflict {
                    current_revision: proj.value.draft.revision,
                    expected_revision: Revision::new(req_rev),
                    command_id: None,
                },
                None,
            ));
        }
        Ok(SnapshotProjection {
            value: project_guided_draft(proj.value),
            cursor: proj.cursor,
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

async fn query_get_guided_setup_validation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: GetGuidedSetupValidationQuery = decode_query_payload(query)?;
    let store = Arc::clone(&state.store);
    let q_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let snap = run_blocking_query("GetGuidedSetupValidation", move || {
        load_guided_validation_scoped(&store, &args, allowed.as_ref(), q_proj)
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

fn load_guided_validation_scoped(
    store: &UnleashStore,
    args: &GetGuidedSetupValidationQuery,
    allowed: Option<&HashSet<ProjectId>>,
    q_proj: Option<ProjectId>,
) -> Result<SnapshotProjection<GuidedSetupValidationProjection>, IpcError> {
    let (val, cursor) = if let Some(ref vid_str) = args.validation_id {
        let vid = parse_uuid_arg(vid_str, "validation_id", None)?;
        let proj = store
            .get_guided_setup_validation(vid)
            .map_err(|e| map_store_or_hidden(&e, None))?;
        let draft_proj = store
            .get_guided_setup_draft(proj.value.draft_id)
            .map_err(|e| map_store_or_hidden(&e, None))?;
        ensure_entity_scope(allowed, q_proj, draft_proj.value.draft.project_id, None)?;
        if let Some(ref did_str) = args.draft_id
            && proj.value.draft_id.to_string() != *did_str
        {
            return Err(hidden_or_not_found(None));
        }
        if let Some(rev) = args.draft_revision
            && proj.value.draft_revision.as_u64() != rev
        {
            return Err(hidden_or_not_found(None));
        }
        (proj.value, proj.cursor)
    } else if let Some(ref did_str) = args.draft_id {
        let did: DraftId = did_str.parse().map_err(|_| invalid_projection())?;
        let draft_proj = store
            .get_guided_setup_draft(did)
            .map_err(|e| map_store_or_hidden(&e, None))?;
        ensure_entity_scope(allowed, q_proj, draft_proj.value.draft.project_id, None)?;
        if let Some(req_rev) = args.draft_revision {
            let vid_opt: Option<String> = store
                .read_snapshot(|conn, _| {
                    conn.query_row(
                        "SELECT validation_id FROM guided_setup_validations
                          WHERE draft_id = ?1 AND draft_revision = ?2
                          ORDER BY validated_at_ms DESC, validation_id DESC
                          LIMIT 1",
                        params![did.to_string(), i64::try_from(req_rev).unwrap_or(i64::MAX)],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(StoreError::from_rusqlite)
                })
                .map_err(|e| store_error_to_ipc_error(&e, None))?;
            let vid_str = vid_opt.ok_or_else(|| hidden_or_not_found(None))?;
            let vid = parse_uuid_arg(&vid_str, "validation_id", None)?;
            let val_proj = store
                .get_guided_setup_validation(vid)
                .map_err(|e| map_store_or_hidden(&e, None))?;
            (val_proj.value, val_proj.cursor)
        } else {
            let val = draft_proj
                .value
                .latest_validation
                .ok_or_else(|| hidden_or_not_found(None))?;
            (val, draft_proj.cursor)
        }
    } else {
        return Err(invalid_projection());
    };
    Ok(SnapshotProjection {
        value: project_guided_validation(val),
        cursor,
    })
}

async fn query_get_setup_preview(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let args: GetSetupPreviewQuery = decode_query_payload(query)?;
    let did_str = args.draft_id.as_deref().ok_or_else(invalid_projection)?;
    let draft_id: DraftId = did_str.parse().map_err(|_| invalid_projection())?;
    let store = Arc::clone(&state.store);
    let q_proj = query.project_id;
    let allowed = session.allowed_projects.clone();
    let snap = run_blocking_query("GetSetupPreview", move || {
        let detail = store
            .get_guided_setup_draft(draft_id)
            .map_err(|e| map_store_or_hidden(&e, None))?;
        ensure_entity_scope(
            allowed.as_ref(),
            q_proj,
            detail.value.draft.project_id,
            None,
        )?;
        if let Some(ref tid) = args.template_id
            && detail.value.draft.template_version_id != *tid
            && !detail
                .value
                .draft
                .template_version_id
                .starts_with(&format!("{tid}@"))
        {
            return Err(invalid_projection());
        }
        if let Some(req_rev) = args.draft_revision
            && detail.value.draft.revision.as_u64() != req_rev
        {
            return Err(store_error_to_ipc_error(
                &StoreError::RevisionConflict {
                    current_revision: detail.value.draft.revision,
                    expected_revision: Revision::new(req_rev),
                    command_id: None,
                },
                None,
            ));
        }
        let preview = store
            .get_setup_preview(draft_id)
            .map_err(|e| store_error_to_ipc_error(&e, None))?;
        Ok(SnapshotProjection {
            value: project_setup_preview(&detail.value, preview.value),
            cursor: preview.cursor,
        })
    })
    .await?;
    query_projection_response(query.request_id, snap)
}

// ============================================================================
// Handlers des 14 Commandes
// ============================================================================

fn finish_cmd_with_marker(
    store: &UnleashStore,
    gate: &CommandExecutionGate,
    receipt: CommandReceipt,
    replayed: bool,
) -> Result<(CommandReceipt, bool), IpcError> {
    let Some(marker) = gate.marker() else {
        return Ok((receipt, !replayed));
    };
    let cid = receipt.command_id;
    if replayed {
        if let Some(stored_hash) = read_stored_wire_marker(store, receipt.receipt_id, cid)?
            && stored_hash != marker.marker_hash
        {
            return Err(store_error_to_ipc_error(
                &StoreError::IdempotencyConflict { command_id: cid },
                Some(cid),
            ));
        }
        return Ok((receipt, false));
    }
    let in_ro_recovery = match store.daemon_state() {
        Ok(daemon) => daemon.mode == DaemonMode::ReadOnlyRecovery,
        Err(err) => {
            tracing::warn!(
                command_id = %cid,
                error = %err,
                "Lecture daemon_state impossible avant écriture du marqueur wire_digest_v2"
            );
            true
        }
    };
    if in_ro_recovery {
        tracing::warn!(
            command_id = %cid,
            receipt_id = %receipt.receipt_id,
            "Marqueur wire_digest_v2 non écrit : daemon en mode read_only_recovery ou état inconnu après TX1"
        );
        return Ok((receipt, true));
    }
    if let Err(err) = persist_wire_marker(store, receipt.receipt_id, marker, cid) {
        tracing::warn!(
            command_id = %cid,
            receipt_id = %receipt.receipt_id,
            error = %err.message,
            "Échec post-commit d'écriture du marqueur CAS wire_digest_v2 ; reçu conservé pour publication"
        );
    }
    Ok((receipt, true))
}

async fn handle_create_goal(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: CreateGoalPayload = decode_command_payload(&cmd, "Payload CreateGoal invalide")?;
    let store = Arc::clone(&state.store);
    let session_clone = session.clone();
    let (receipt, newly_committed) = run_blocking_cmd(cid, "CreateGoal", move || {
        execute_create_goal(&store, &session_clone, &cmd, payload)
    })
    .await?;

    publish_command_events(state, &receipt, 1, newly_committed, false).await;
    Ok(receipt)
}

fn execute_create_goal(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    payload: CreateGoalPayload,
) -> Result<(CommandReceipt, bool), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false));
    }

    let project_id = cmd
        .project_id
        .ok_or_else(|| invalid_cmd_arg(cid, "CreateGoal requiert project_id non nul"))?;
    if project_id.as_uuid().is_nil() || cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd_arg(
            cid,
            "CreateGoal requiert project_id et aggregate_id non nuls",
        ));
    }
    if payload.title.trim().is_empty() || payload.definition_ref.trim().is_empty() {
        return Err(invalid_cmd_arg(
            cid,
            "CreateGoal exige title et definition_ref non vides",
        ));
    }
    if let Some(prio) = payload.priority
        && !(1..=10).contains(&prio)
    {
        return Err(invalid_cmd_arg(
            cid,
            "La priorité du goal doit être comprise entre 1 et 10",
        ));
    }

    let (owner_principal_id, owner_agent_id) =
        validate_create_goal_owner_input(session, &payload, cid)?;
    precheck_create_goal_target(
        store,
        session.allowed_projects.as_ref(),
        project_id,
        owner_agent_id,
        gate.is_legacy_replay(),
        cid,
    )?;
    if owner_principal_id.is_some() && !gate.is_legacy_replay() {
        ensure_principal_registered_sync(store, session, cid)?;
    }

    let prepared = build_create_goal_prepared(
        session,
        cmd,
        project_id,
        owner_principal_id,
        owner_agent_id,
        payload,
    );
    let outcome = store
        .commit_command(prepared.req)
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    let (receipt, newly_committed) = split_commit_outcome(outcome);
    finish_cmd_with_marker(store, &gate, receipt, !newly_committed)
}

fn build_create_goal_prepared(
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    project_id: ProjectId,
    owner_principal_id: Option<String>,
    owner_agent_id: Option<AgentId>,
    payload: CreateGoalPayload,
) -> PreparedCommand {
    let goal_id = GoalId::from_uuid(cmd.aggregate_id);
    let mut ev_payload = Map::new();
    ev_payload.insert(String::from("goal_id"), Value::String(goal_id.to_string()));
    ev_payload.insert(String::from("title"), Value::String(payload.title));
    ev_payload.insert(
        String::from("definition_ref"),
        Value::String(payload.definition_ref.clone()),
    );
    ev_payload.insert(
        String::from("completion_policy"),
        Value::String(payload.completion_policy.to_string()),
    );
    ev_payload.insert(String::from("criteria"), json!(payload.criteria));
    ev_payload.insert(String::from("constraints"), json!(payload.constraints));
    if let Some(p) = payload.priority {
        ev_payload.insert(String::from("priority"), json!(p));
    }

    simple_prepared_command(
        session,
        cmd.clone(),
        AggregateKind::Goal,
        ReceiptState::Completed,
        Some(format!("goal:{goal_id}")),
        CommandMutation::CreateGoal {
            goal_id,
            project_id,
            owner_principal_id,
            owner_agent_id,
            completion_policy: payload.completion_policy,
            definition_ref: payload.definition_ref,
        },
        vec![EventAppendSpec {
            event_type: String::from("GoalCreated"),
            aggregate_type: AggregateKind::Goal,
            aggregate_id: goal_id.as_uuid(),
            aggregate_revision: Revision::new(1),
            project_id: Some(project_id),
            correlation_id: cmd.request_id.as_uuid(),
            causation_kind: EventCausationKind::Command,
            causation_id: None,
            payload: ev_payload,
            sensitivity: Sensitivity::Project,
            outbox_destinations: Vec::new(),
        }],
    )
}

fn validate_create_goal_owner_input(
    session: &AuthenticatedSession,
    payload: &CreateGoalPayload,
    cid: CommandId,
) -> Result<(Option<String>, Option<AgentId>), IpcError> {
    match payload.owner_kind.unwrap_or(OwnerKind::User) {
        OwnerKind::User => {
            if let Some(ref oid) = payload.owner_id
                && oid != &session.actor_ref
                && oid != session.actor_id.as_str()
            {
                return Err(IpcError::from_reason(
                    ReasonCode::OperationNotAuthorized,
                    "Usurpation de propriétaire humain refusée sur CreateGoal",
                )
                .with_command_id(cid));
            }
            if payload.completion_policy == CompletionPolicy::OwnerAgent {
                return Err(IpcError::from_reason(
                    ReasonCode::ContractRejected,
                    "completion_policy=owner_agent exige un owner_kind=agent",
                )
                .with_command_id(cid));
            }
            Ok((Some(session.actor_ref.clone()), None))
        }
        OwnerKind::Agent => {
            let oid = payload
                .owner_id
                .as_deref()
                .ok_or_else(|| invalid_cmd_arg(cid, "owner_kind=agent exige owner_id"))?;
            let agent_id: AgentId = oid
                .parse()
                .map_err(|_| invalid_cmd_arg(cid, "owner_id d'agent invalide"))?;
            Ok((None, Some(agent_id)))
        }
        _ => Err(invalid_cmd_arg(cid, "owner_kind inconnu")),
    }
}

fn precheck_create_goal_target(
    store: &UnleashStore,
    allowed: Option<&HashSet<ProjectId>>,
    project_id: ProjectId,
    owner_agent_id: Option<AgentId>,
    is_legacy_replay: bool,
    cid: CommandId,
) -> Result<(), IpcError> {
    let target = store
        .read_snapshot(|conn, _| {
            let proj_exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)",
                    [project_id.to_string()],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)?;
            if !proj_exists {
                return Err(StoreError::NotFound("projet cible".to_owned()));
            }
            if let Some(aid) = owner_agent_id {
                let row: Option<(Option<String>, String)> = conn
                    .query_row(
                        "SELECT project_id, state FROM agents WHERE agent_id = ?1",
                        [aid.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(StoreError::from_rusqlite)?;
                let Some((ag_proj_str, ag_state)) = row else {
                    return Err(StoreError::NotFound("agent propriétaire".to_owned()));
                };
                let ag_proj = ag_proj_str.map(|s| s.parse::<ProjectId>()).transpose()?;
                return Ok(Some((ag_proj, ag_state)));
            }
            Ok(None)
        })
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    if let Some((ag_proj, ag_state)) = target {
        ensure_entity_scope(allowed, Some(project_id), ag_proj, Some(cid))?;
        if !is_legacy_replay && ag_state == "retired" {
            return Err(store_error_to_ipc_error(
                &StoreError::ContractViolation {
                    reason: Some(ReasonCode::TerminalImmutable),
                    message: "agent propriétaire retired".to_owned(),
                },
                Some(cid),
            ));
        }
    }
    Ok(())
}

async fn handle_revise_goal(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: ReviseGoalPayload = decode_command_payload(cmd, "Payload ReviseGoal invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();
    let (receipt, newly_committed, extra_cursors) =
        run_blocking_cmd(cid, "ReviseGoal", move || {
            execute_revise_goal(
                &store,
                &session_clone,
                &cmd_clone,
                allowed.as_ref(),
                payload,
            )
        })
        .await?;

    publish_command_and_extra_events(state, &receipt, &extra_cursors, newly_committed).await;
    Ok(receipt)
}

fn execute_revise_goal(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    payload: ReviseGoalPayload,
) -> Result<(CommandReceipt, bool, Vec<EventCursor>), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false, Vec::new()));
    }
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd_arg(
            cid,
            "ReviseGoal requiert aggregate_id non nul",
        ));
    }
    if payload.title.is_some()
        || payload.criteria.is_some()
        || payload.constraints.is_some()
        || payload.priority.is_some()
    {
        return Err(invalid_cmd_arg(
            cid,
            "Champs non supportés par la révision de goal (title, criteria, constraints, priority)",
        ));
    }
    if payload
        .definition_ref
        .as_deref()
        .is_some_and(|s| s.trim().is_empty())
    {
        return Err(invalid_cmd_arg(cid, "definition_ref ne peut pas être vide"));
    }
    let has_patch = payload.definition_ref.is_some() || payload.completion_policy.is_some();
    let reason = match payload.reason {
        Some(r) => r,
        None if has_patch => String::from("Révision explicite du goal"),
        None => {
            return Err(invalid_cmd_arg(
                cid,
                "ReviseGoal exige reason, definition_ref ou completion_policy",
            ));
        }
    };

    let goal_id = GoalId::from_uuid(cmd.aggregate_id);
    let goal_proj = store
        .get_goal(goal_id)
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    ensure_entity_scope(
        allowed,
        cmd.project_id,
        Some(goal_proj.value.project_id),
        Some(cid),
    )?;
    let res = store
        .revise_goal_with(
            ReviseGoalRequest {
                actor_id: session.actor_id.clone(),
                command_id: cid,
                request_id: cmd.request_id,
                authority_generation: cmd.authority_generation,
                goal_id,
                expected_revision: cmd.expected_revision,
                definition_ref: payload.definition_ref,
                completion_policy: payload
                    .completion_policy
                    .map(map_completion_policy_to_store),
                state: None,
                reason,
            },
            &crate::scheduler_wakeup::HARNESS_PROGRESS_POLICY,
        )
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    let extra_cursors = res.extra_event_cursors;
    let (receipt, newly_committed) =
        finish_cmd_with_marker(store, &gate, res.receipt, res.replayed)?;
    Ok((receipt, newly_committed, extra_cursors))
}

async fn handle_revise_mission(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: ReviseMissionPayload =
        decode_command_payload(cmd, "Payload ReviseMission invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();
    let (receipt, newly_committed, extra_cursors) =
        run_blocking_cmd(cid, "ReviseMission", move || {
            execute_revise_mission(
                &store,
                &session_clone,
                &cmd_clone,
                allowed.as_ref(),
                payload,
            )
        })
        .await?;

    publish_command_and_extra_events(state, &receipt, &extra_cursors, newly_committed).await;
    Ok(receipt)
}

fn execute_revise_mission(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    mut payload: ReviseMissionPayload,
) -> Result<(CommandReceipt, bool, Vec<EventCursor>), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false, Vec::new()));
    }
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd_arg(
            cid,
            "ReviseMission requiert aggregate_id non nul",
        ));
    }
    if payload.title.is_some() || payload.mandate.is_some() || payload.dependencies.is_some() {
        return Err(invalid_cmd_arg(
            cid,
            "Champs non supportés par la révision de mission (title, mandate, dependencies)",
        ));
    }
    let has_patch = payload.completion_policy.is_some() || payload.leader_agent_id.is_some();
    let reason = match payload.reason.take() {
        Some(r) => r,
        None if has_patch => String::from("Révision explicite de mission"),
        None => {
            return Err(invalid_cmd_arg(
                cid,
                "ReviseMission exige reason, completion_policy ou leader_agent_id",
            ));
        }
    };

    let mission_id = MissionId::from_uuid(cmd.aggregate_id);
    let mission = store
        .get_mission(mission_id)
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    ensure_entity_scope(
        allowed,
        cmd.project_id,
        Some(mission.value.project_id),
        Some(cid),
    )?;
    if let Some(leader_id) = payload.leader_agent_id {
        verify_mission_leader_scope(store, allowed, mission.value.project_id, leader_id, cid)?;
    }
    let res = store
        .revise_mission_with(
            ReviseMissionRequest {
                actor_id: session.actor_id.clone(),
                command_id: cid,
                request_id: cmd.request_id,
                authority_generation: cmd.authority_generation,
                mission_id,
                expected_revision: cmd.expected_revision,
                goal_id: None,
                completion_policy: payload
                    .completion_policy
                    .map(map_completion_policy_to_store),
                leader_agent_id: payload.leader_agent_id,
                worktree_id: None,
                reason,
            },
            &crate::scheduler_wakeup::HARNESS_PROGRESS_POLICY,
        )
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    let extra_cursors = res.extra_event_cursors;
    let (receipt, newly_committed) =
        finish_cmd_with_marker(store, &gate, res.receipt, res.replayed)?;
    Ok((receipt, newly_committed, extra_cursors))
}

fn verify_mission_leader_scope(
    store: &UnleashStore,
    allowed: Option<&HashSet<ProjectId>>,
    mission_proj: ProjectId,
    leader_id: AgentId,
    cid: CommandId,
) -> Result<(), IpcError> {
    let leader_row = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT project_id FROM agents WHERE agent_id = ?1",
                [leader_id.to_string()],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    let Some(proj_opt) = leader_row else {
        return Err(hidden_or_not_found(Some(cid)));
    };
    let leader_proj = proj_opt
        .map(|s| s.parse::<ProjectId>())
        .transpose()
        .map_err(|e| store_error_to_ipc_error(&e.into(), Some(cid)))?;
    ensure_entity_scope(allowed, Some(mission_proj), leader_proj, Some(cid))?;
    Ok(())
}

async fn handle_request_agent_reassignment(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: RequestAgentReassignmentPayload =
        decode_command_payload(cmd, "Payload RequestAgentReassignment invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();
    let (receipt, newly_committed) = run_blocking_cmd(cid, "RequestAgentReassignment", move || {
        execute_agent_reassignment(
            &store,
            &session_clone,
            &cmd_clone,
            allowed.as_ref(),
            payload,
        )
    })
    .await?;

    publish_command_events(state, &receipt, 1, newly_committed, false).await;
    Ok(receipt)
}

fn execute_agent_reassignment(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    payload: RequestAgentReassignmentPayload,
) -> Result<(CommandReceipt, bool), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false));
    }
    if let Some(aid) = payload.agent_id {
        ensure_matching_aggregate_id(cmd.aggregate_id, aid.as_uuid(), cid, "agent_id")?;
    }
    let agent_id = payload
        .agent_id
        .unwrap_or_else(|| AgentId::from_uuid(cmd.aggregate_id));
    if agent_id.as_uuid().is_nil() {
        return Err(invalid_cmd_arg(cid, "agent_id nul interdit"));
    }
    let drain_policy = match payload.drain_policy {
        None | Some(ReassignmentDrainPolicy::SafePoint) => StoreReassignmentDrainPolicy::SafePoint,
        Some(
            ReassignmentDrainPolicy::ImmediateCheckpoint
            | ReassignmentDrainPolicy::AfterCurrentStep,
        ) => StoreReassignmentDrainPolicy::CheckpointThenReassign,
        Some(_) => return Err(invalid_cmd_arg(cid, "drain_policy inconnue")),
    };
    let reason = payload
        .reason
        .unwrap_or_else(|| String::from("Réaffectation demandée via IPC"));

    let agent_proj_opt = load_agent_project_scoped(store, agent_id, cid)?;
    ensure_entity_scope(allowed, cmd.project_id, agent_proj_opt, Some(cid))?;
    let new_org_parent = match payload.destination_mission_id {
        Some(dest_mid) => {
            let dest_m = store
                .get_mission(dest_mid)
                .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
            ensure_entity_scope(
                allowed,
                cmd.project_id,
                Some(dest_m.value.project_id),
                Some(cid),
            )?;
            if agent_proj_opt.is_some_and(|ap| ap != dest_m.value.project_id) {
                return Err(invalid_cmd_arg(
                    cid,
                    "destination_mission_id hors du projet de l'agent",
                ));
            }
            dest_m.value.leader_agent_id.or(dest_m.value.owner_agent_id)
        }
        None => None,
    };

    let res = store
        .request_agent_reassignment_with(
            RequestAgentReassignmentRequest {
                actor_id: session.actor_id.clone(),
                command_id: cid,
                request_id: cmd.request_id,
                authority_generation: cmd.authority_generation,
                agent_id,
                expected_revision: cmd.expected_revision,
                new_organization_parent_id: new_org_parent,
                new_project_id: cmd.project_id,
                target_mission_id: payload.destination_mission_id,
                role_version_id: None,
                scope_id: payload.destination_scope_id,
                scope_revision: None,
                drain_policy,
                reason,
            },
            validate_reparent_with_harness,
        )
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    finish_cmd_with_marker(store, &gate, res.receipt, res.replayed)
}

fn load_agent_project_scoped(
    store: &UnleashStore,
    agent_id: AgentId,
    cid: CommandId,
) -> Result<Option<ProjectId>, IpcError> {
    let row: Option<Option<String>> = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT project_id FROM agents WHERE agent_id = ?1",
                [agent_id.to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    let Some(p_opt) = row else {
        return Err(hidden_or_not_found(Some(cid)));
    };
    p_opt
        .map(|s| s.parse::<ProjectId>())
        .transpose()
        .map_err(|e| store_error_to_ipc_error(&e.into(), Some(cid)))
}

async fn handle_request_dependency(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: RequestDependencyPayload =
        decode_command_payload(cmd, "Payload RequestDependency invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = run_blocking_cmd(cid, "RequestDependency", move || {
        execute_request_dependency(
            &store,
            &session_clone,
            &cmd_clone,
            allowed.as_ref(),
            payload,
        )
    })
    .await?;

    publish_command_events(state, &receipt, 1, newly_committed, false).await;
    Ok(receipt)
}

fn execute_request_dependency(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    payload: RequestDependencyPayload,
) -> Result<(CommandReceipt, bool), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false));
    }
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd_arg(
            cid,
            "RequestDependency requiert aggregate_id non nul",
        ));
    }
    if payload.reason.is_some() {
        return Err(invalid_cmd_arg(
            cid,
            "Le champ reason n'est pas supporté sur RequestDependency",
        ));
    }

    let prod = store
        .get_mission(payload.producer_mission_id)
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    let cons = store
        .get_mission(payload.consumer_mission_id)
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    ensure_entity_scope(
        allowed,
        cmd.project_id,
        Some(prod.value.project_id),
        Some(cid),
    )?;
    ensure_entity_scope(
        allowed,
        cmd.project_id,
        Some(cons.value.project_id),
        Some(cid),
    )?;
    if prod.value.project_id != cons.value.project_id {
        return Err(invalid_cmd_arg(
            cid,
            "producer_mission_id et consumer_mission_id appartiennent à des projets différents",
        ));
    }

    let _res = store
        .request_dependency(RequestDependencyRequest {
            command: KnowledgeCommandContext {
                actor_id: session.actor_id.clone(),
                command_id: cid,
                request_id: cmd.request_id,
                authority_generation: cmd.authority_generation,
            },
            dependency_id: cmd.aggregate_id.to_string(),
            project_id: prod.value.project_id,
            producer_mission_id: payload.producer_mission_id,
            consumer_mission_id: payload.consumer_mission_id,
            expected_resource_ref: payload.expected_resource_ref,
            condition: Value::Object(payload.condition.unwrap_or_default()),
            state: DependencyEdgeState::Pending,
            satisfied_evidence_id: None,
            expected_revision: cmd.expected_revision,
        })
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;

    let receipt = match store
        .inspect_command_receipt(&session.actor_id, cid)
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
    {
        ReceiptInspectionOutcome::Full(full) => full.receipt,
        ReceiptInspectionOutcome::Tombstone { receipt_id, .. } => {
            return Err(store_error_to_ipc_error(
                &StoreError::IdempotencyWindowExpired {
                    command_id: cid,
                    receipt_id,
                },
                Some(cid),
            ));
        }
    };
    let won_by_other_request = store
        .read_snapshot(|conn, _| {
            let corr: Option<String> = conn
                .query_row(
                    "SELECT correlation_id
                       FROM events
                      WHERE stream_id = ?1 AND sequence = ?2
                      LIMIT 1",
                    params![
                        receipt.event_cursor.stream_id.to_string(),
                        i64::try_from(receipt.event_cursor.sequence.as_u64()).unwrap_or(0),
                    ],
                    |r| r.get(0),
                )
                .optional()
                .map_err(StoreError::from_rusqlite)?;
            Ok(corr.is_some_and(|c| c != cmd.request_id.to_string()))
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    let replayed = gate.is_legacy_replay()
        || won_by_other_request
        || read_stored_wire_marker(store, receipt.receipt_id, cid)?.is_some();
    finish_cmd_with_marker(store, &gate, receipt, replayed)
}

async fn handle_send_human_message(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: SendHumanMessagePayload =
        decode_command_payload(cmd, "Payload SendHumanMessage invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed, extra_cursors) =
        run_blocking_cmd(cid, "SendHumanMessage", move || {
            execute_send_human_message(
                &store,
                &session_clone,
                &cmd_clone,
                allowed.as_ref(),
                payload,
            )
        })
        .await?;

    publish_command_and_extra_events(state, &receipt, &extra_cursors, newly_committed).await;
    if newly_committed {
        crate::conversation_service::start_for_receipt(state, receipt.receipt_id);
    }
    Ok(receipt)
}

fn build_message_attachments(payload: &SendHumanMessagePayload) -> Vec<MessageAttachment> {
    let mut attachments: Vec<MessageAttachment> = payload
        .attachments
        .iter()
        .map(|att| MessageAttachment {
            kind: att.kind.clone(),
            target_ref: att.id.clone(),
            label: String::new(),
            version: att.version.clone(),
            digest: att.digest,
        })
        .collect();
    for cit in &payload.citations {
        attachments.push(MessageAttachment {
            kind: String::from("citation"),
            target_ref: cit.clone(),
            label: cit.clone(),
            version: None,
            digest: None,
        });
    }
    attachments
}

fn load_existing_conversation_optional(
    store: &UnleashStore,
    conv_id: Option<Uuid>,
    cid: CommandId,
) -> Result<Option<ConversationRecord>, IpcError> {
    let Some(cid_uuid) = conv_id else {
        return Ok(None);
    };
    match store.get_conversation(StoreGetConversationQuery {
        conversation_id: cid_uuid,
        limit: Some(1),
        offset: Some(0),
    }) {
        Ok(snap) => Ok(Some(snap.value.conversation)),
        Err(StoreError::NotFound(_)) => Ok(None),
        Err(err) => Err(store_error_to_ipc_error(&err, Some(cid))),
    }
}

fn execute_send_human_message(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    payload: SendHumanMessagePayload,
) -> Result<(CommandReceipt, bool, Vec<EventCursor>), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false, Vec::new()));
    }

    let conv_id = match payload.conversation_id.as_deref() {
        Some(raw) => {
            let parsed = parse_uuid_arg(raw, "conversation_id", Some(cid))?;
            ensure_matching_aggregate_id(cmd.aggregate_id, parsed, cid, "conversation_id")?;
            Some(parsed)
        }
        None => (!cmd.aggregate_id.is_nil()).then_some(cmd.aggregate_id),
    };
    let existing_conv = load_existing_conversation_optional(store, conv_id, cid)?;

    let is_legacy_replay = gate.is_legacy_replay();
    let (subject_kind, subject_id, effective_mission, base_proj) =
        resolve_message_conversation_subject(
            existing_conv.as_ref(),
            conv_id.is_some(),
            &payload,
            cmd,
            allowed,
            is_legacy_replay,
        )?;
    let effective_proj = match effective_mission {
        Some(mid) => {
            let mission = store
                .get_mission(mid)
                .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
            ensure_entity_scope(
                allowed,
                base_proj,
                Some(mission.value.project_id),
                Some(cid),
            )?
        }
        None => base_proj,
    };
    if let Some(aid) = payload.recipient_agent_id {
        verify_message_recipient_scope(store, allowed, effective_proj, aid, cid)?;
    }

    let store_audience =
        resolve_message_audience(store, &payload, effective_mission, is_legacy_replay, cid)?;

    let attachments = build_message_attachments(&payload);
    let visible_to_n2 = store_audience != StoreMessageAudience::Direct;
    let needs_processing = payload.assistant_request.is_none()
        && (payload.recipient_agent_id.is_some()
            || matches!(
                store_audience,
                StoreMessageAudience::Direct
                    | StoreMessageAudience::N2Visible
                    | StoreMessageAudience::Mission
            ));

    if !is_legacy_replay {
        ensure_principal_registered_sync(store, session, cid)?;
    }
    let request = SendHumanMessageRequest {
        actor_id: session.actor_id.clone(),
        command_id: cid,
        request_id: cmd.request_id,
        authority_generation: cmd.authority_generation,
        conversation_id: conv_id.or_else(|| {
            payload
                .assistant_request
                .as_ref()
                .map(|_| cmd.command_id.as_uuid())
        }),
        project_id: effective_proj,
        mission_id: effective_mission,
        subject_kind,
        subject_id,
        title: None,
        sender_principal_id: session.actor_ref.clone(),
        recipient_agent_id: payload.recipient_agent_id,
        audience: store_audience,
        body_text: payload.body,
        attachments,
        visible_to_n2,
        needs_processing,
        scheduled_invocation_id: None,
    };
    let res = match payload.assistant_request {
        Some(assistant) => store.send_human_message_with_assistant(
            request,
            assistant,
            &crate::scheduler_wakeup::HARNESS_PROGRESS_POLICY,
        ),
        None => store
            .send_human_message_with(request, &crate::scheduler_wakeup::HARNESS_PROGRESS_POLICY),
    }
    .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    let extra_cursors = res.extra_event_cursors;
    let (receipt, newly_committed) =
        finish_cmd_with_marker(store, &gate, res.receipt, res.replayed)?;
    Ok((receipt, newly_committed, extra_cursors))
}

fn resolve_message_audience(
    store: &UnleashStore,
    payload: &SendHumanMessagePayload,
    effective_mission: Option<MissionId>,
    is_legacy_replay: bool,
    cid: CommandId,
) -> Result<StoreMessageAudience, IpcError> {
    let store_audience = match payload.audience {
        Some(aud) => map_message_audience_to_store(aud, cid)?,
        None if payload.recipient_agent_id.is_some() => StoreMessageAudience::Direct,
        None if effective_mission.is_some() => StoreMessageAudience::Mission,
        None => StoreMessageAudience::Project,
    };
    if !is_legacy_replay
        && store_audience == StoreMessageAudience::Direct
        && payload.recipient_agent_id.is_some()
    {
        reject_direct_message_under_forbidden_run(
            store,
            effective_mission,
            payload.recipient_agent_id,
            cid,
        )?;
    }

    Ok(store_audience)
}

fn resolve_message_conversation_subject(
    existing_conv: Option<&ConversationRecord>,
    has_conv_id: bool,
    payload: &SendHumanMessagePayload,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    is_legacy_replay: bool,
) -> Result<
    (
        ConversationSubjectKind,
        String,
        Option<MissionId>,
        Option<ProjectId>,
    ),
    IpcError,
> {
    let cid = cmd.command_id;
    let cmd_proj = cmd.project_id;
    let expected_revision = cmd.expected_revision;
    if let Some(conv) = existing_conv {
        let scoped_proj = ensure_entity_scope(allowed, cmd_proj, conv.project_id, Some(cid))?;
        if !is_legacy_replay && expected_revision != conv.revision {
            return Err(store_error_to_ipc_error(
                &StoreError::RevisionConflict {
                    current_revision: conv.revision,
                    expected_revision,
                    command_id: Some(cid),
                },
                Some(cid),
            ));
        }
        if !is_legacy_replay
            && let Some(req_mid) = payload.mission_id
            && conv.mission_id != Some(req_mid)
        {
            return Err(invalid_cmd_arg(
                cid,
                "mission_id incompatible avec la conversation existante",
            ));
        }
        return Ok((
            conv.subject_kind,
            conv.subject_id.clone(),
            payload.mission_id.or(conv.mission_id),
            scoped_proj,
        ));
    }
    if !is_legacy_replay && expected_revision != Revision::INITIAL {
        if has_conv_id {
            return Err(hidden_or_not_found(Some(cid)));
        }
        return Err(store_error_to_ipc_error(
            &StoreError::RevisionConflict {
                current_revision: Revision::INITIAL,
                expected_revision,
                command_id: Some(cid),
            },
            Some(cid),
        ));
    }
    if let Some(mid) = payload.mission_id {
        return Ok((
            ConversationSubjectKind::Mission,
            mid.to_string(),
            Some(mid),
            cmd_proj,
        ));
    }
    if let Some(aid) = payload.recipient_agent_id {
        return Ok((
            ConversationSubjectKind::Agent,
            aid.to_string(),
            None,
            cmd_proj,
        ));
    }
    if let Some(pid) = cmd_proj {
        return Ok((
            ConversationSubjectKind::Project,
            pid.to_string(),
            None,
            Some(pid),
        ));
    }
    Ok((
        ConversationSubjectKind::Global,
        String::from("global"),
        None,
        None,
    ))
}

fn verify_message_recipient_scope(
    store: &UnleashStore,
    allowed: Option<&HashSet<ProjectId>>,
    effective_proj: Option<ProjectId>,
    recipient: AgentId,
    cid: CommandId,
) -> Result<(), IpcError> {
    let ag_info = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT project_id, level FROM agents WHERE agent_id = ?1",
                [recipient.to_string()],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    let Some((proj_opt, level)) = ag_info else {
        return Err(hidden_or_not_found(Some(cid)));
    };
    let parsed = proj_opt
        .map(|s| s.parse::<ProjectId>())
        .transpose()
        .map_err(|e| store_error_to_ipc_error(&e.into(), Some(cid)))?;
    if let Some(ag_pid) = parsed {
        ensure_entity_scope(allowed, effective_proj, Some(ag_pid), Some(cid))?;
    } else {
        if allowed.is_some() {
            return Err(hidden_or_not_found(Some(cid)));
        }
        if level != "N+2" && effective_proj.is_some() {
            return Err(invalid_cmd_arg(
                cid,
                "agent sans projet incompatible avec le projet ciblé",
            ));
        }
    }
    Ok(())
}

fn reject_direct_message_under_forbidden_run(
    store: &UnleashStore,
    mission_id: Option<MissionId>,
    recipient_agent_id: Option<AgentId>,
    cid: CommandId,
) -> Result<(), IpcError> {
    let has_forbidden: bool = store
        .read_snapshot(|conn, _| {
            if let Some(mid) = mission_id {
                let by_mission: bool = conn
                    .query_row(
                        "SELECT EXISTS(
                            SELECT 1
                              FROM automation_runs ar
                              JOIN workflow_runs wr ON wr.run_id = ar.run_id
                             WHERE wr.mission_id = ?1
                               AND ar.model_policy = 'forbidden'
                               AND wr.state NOT IN ('succeeded', 'failed', 'cancelled')
                         )",
                        [mid.to_string()],
                        |r| r.get(0),
                    )
                    .map_err(StoreError::from_rusqlite)?;
                if by_mission {
                    return Ok(true);
                }
            }
            if let Some(aid) = recipient_agent_id {
                let by_agent: bool = conn
                    .query_row(
                        "SELECT EXISTS(
                            SELECT 1
                              FROM automation_runs ar
                              JOIN workflow_runs wr ON wr.run_id = ar.run_id
                             WHERE ar.model_policy = 'forbidden'
                               AND wr.state NOT IN ('succeeded', 'failed', 'cancelled')
                               AND (
                                   EXISTS (
                                       SELECT 1 FROM mission_assignments ma
                                        WHERE ma.mission_id = wr.mission_id
                                          AND ma.agent_id = ?1
                                          AND ma.state = 'active'
                                   )
                                   OR EXISTS (
                                       SELECT 1 FROM missions m
                                        WHERE m.mission_id = wr.mission_id
                                          AND (m.leader_agent_id = ?1 OR m.owner_agent_id = ?1)
                                          AND m.state NOT IN ('succeeded', 'failed', 'cancelled')
                                   )
                                   OR EXISTS (
                                       SELECT 1 FROM invocations i
                                        WHERE i.run_id = wr.run_id
                                          AND i.agent_id = ?1
                                          AND i.state NOT IN ('completed', 'failed', 'cancelled')
                                   )
                               )
                         )",
                        [aid.to_string()],
                        |r| r.get(0),
                    )
                    .map_err(StoreError::from_rusqlite)?;
                return Ok(by_agent);
            }
            Ok(false)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    if has_forbidden {
        return Err(store_error_to_ipc_error(
            &StoreError::CapabilityDenied {
                reason: ReasonCode::ModelCallsForbidden,
                message: "Réveil ou adressage direct d'agent interdit sous run forbidden"
                    .to_owned(),
            },
            Some(cid),
        ));
    }
    Ok(())
}

async fn handle_request_interruption(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: RequestInterruptionPayload =
        decode_command_payload(cmd, "Payload RequestInterruption invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = run_blocking_cmd(cid, "RequestInterruption", move || {
        execute_request_interruption(
            &store,
            &session_clone,
            &cmd_clone,
            allowed.as_ref(),
            payload,
        )
    })
    .await?;

    publish_command_events(state, &receipt, 1, newly_committed, false).await;
    Ok(receipt)
}

fn execute_request_interruption(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    payload: RequestInterruptionPayload,
) -> Result<(CommandReceipt, bool), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false));
    }
    let (target, entity_proj_opt, terminal_attempt) =
        resolve_interruption_target(store, allowed, cmd, &payload, cid)?;
    let reason = payload
        .reason
        .unwrap_or_else(|| String::from("Interruption demandée via IPC"));
    ensure_entity_scope(allowed, cmd.project_id, entity_proj_opt, Some(cid))?;
    if !gate.is_legacy_replay() && terminal_attempt {
        return Err(store_error_to_ipc_error(
            &StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: "Tentative déjà terminale : interruption refusée".to_owned(),
            },
            Some(cid),
        ));
    }

    let res = store
        .request_interruption(RequestInterruptionRequest {
            actor_id: session.actor_id.clone(),
            command_id: cid,
            request_id: cmd.request_id,
            authority_generation: cmd.authority_generation,
            target,
            expected_revision: cmd.expected_revision,
            reason,
        })
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    finish_cmd_with_marker(store, &gate, res.receipt, res.replayed)
}

fn resolve_interruption_target(
    store: &UnleashStore,
    allowed: Option<&HashSet<ProjectId>>,
    cmd: &CommandEnvelope,
    payload: &RequestInterruptionPayload,
    cid: CommandId,
) -> Result<(InterruptionTarget, Option<ProjectId>, bool), IpcError> {
    let raw_uuid = match payload.target_id.as_deref() {
        Some(raw) => {
            let parsed = parse_uuid_arg(raw, "target_id", Some(cid))?;
            ensure_matching_aggregate_id(cmd.aggregate_id, parsed, cid, "target_id")?;
            parsed
        }
        None => cmd.aggregate_id,
    };
    if raw_uuid.is_nil() && payload.agent_id.is_none() {
        return Err(invalid_cmd_arg(cid, "Cible d'interruption requise"));
    }
    match payload.target_kind {
        Some(InterruptionTargetKind::Mission) => {
            let mission_id = MissionId::from_uuid(raw_uuid);
            let m = store
                .get_mission(mission_id)
                .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
            Ok((
                InterruptionTarget::Mission(mission_id),
                Some(m.value.project_id),
                false,
            ))
        }
        Some(InterruptionTargetKind::Attempt) => store
            .read_snapshot(|conn, _| {
                let row: Option<(String, String, Option<String>)> = conn
                    .query_row(
                        "SELECT ia.invocation_id, ia.state, a.project_id
                           FROM invocation_attempts ia
                           JOIN invocations i ON i.invocation_id = ia.invocation_id
                           JOIN agents a ON a.agent_id = i.agent_id
                          WHERE ia.attempt_id = ?1",
                        [raw_uuid.to_string()],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()
                    .map_err(StoreError::from_rusqlite)?;
                let Some((inv_str, att_state, proj_str)) = row else {
                    return Err(StoreError::NotFound("tentative".to_owned()));
                };
                let inv_id: InvocationId = inv_str.parse()?;
                let proj = proj_str.map(|s| s.parse::<ProjectId>()).transpose()?;
                let is_term = matches!(att_state.as_str(), "ended" | "failed" | "fenced");
                Ok((InterruptionTarget::Invocation(inv_id), proj, is_term))
            })
            .map_err(|e| map_store_or_hidden(&e, Some(cid))),
        Some(InterruptionTargetKind::Invocation) => {
            let inv_id = InvocationId::from_uuid(raw_uuid);
            let proj = lookup_invocation_project(store, inv_id, cid)?;
            Ok((InterruptionTarget::Invocation(inv_id), proj, false))
        }
        None => {
            if payload.target_id.is_none()
                && let Some(aid) = payload.agent_id
            {
                let ag_proj = load_agent_project_scoped(store, aid, cid)?;
                ensure_entity_scope(allowed, cmd.project_id, ag_proj, Some(cid))?;
                let inv_id = lookup_latest_invocation_for_agent(store, aid, cid)?;
                return Ok((InterruptionTarget::Invocation(inv_id), ag_proj, false));
            }
            let inv_id = InvocationId::from_uuid(raw_uuid);
            let proj = lookup_invocation_project(store, inv_id, cid)?;
            Ok((InterruptionTarget::Invocation(inv_id), proj, false))
        }
        Some(_) => Err(invalid_cmd_arg(cid, "target_kind inconnu")),
    }
}

fn lookup_latest_invocation_for_agent(
    store: &UnleashStore,
    aid: AgentId,
    cid: CommandId,
) -> Result<InvocationId, IpcError> {
    store
        .read_snapshot(|conn, _| {
            let inv_row: Option<String> = conn
                .query_row(
                    "SELECT invocation_id
                       FROM invocations
                      WHERE agent_id = ?1
                      ORDER BY CASE WHEN state IN ('completed', 'failed', 'cancelled') THEN 1 ELSE 0 END ASC,
                               created_at_ms DESC
                      LIMIT 1",
                    [aid.to_string()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(StoreError::from_rusqlite)?;
            let Some(inv_str) = inv_row else {
                return Err(StoreError::NotFound("invocation agent".to_owned()));
            };
            inv_str.parse::<InvocationId>().map_err(Into::into)
        })
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))
}

fn lookup_invocation_project(
    store: &UnleashStore,
    inv_id: InvocationId,
    cid: CommandId,
) -> Result<Option<ProjectId>, IpcError> {
    store
        .read_snapshot(|conn, _| {
            let raw: Option<Option<String>> = conn
                .query_row(
                    "SELECT a.project_id
                       FROM invocations i
                       JOIN agents a ON a.agent_id = i.agent_id
                      WHERE i.invocation_id = ?1",
                    [inv_id.to_string()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(StoreError::from_rusqlite)?;
            let Some(proj_opt) = raw else {
                return Err(StoreError::NotFound("invocation".to_owned()));
            };
            proj_opt
                .map(|s| s.parse::<ProjectId>())
                .transpose()
                .map_err(Into::into)
        })
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))
}

async fn handle_request_correction(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: RequestCorrectionPayload =
        decode_command_payload(cmd, "Payload RequestCorrection invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed, extra_cursors) =
        run_blocking_cmd(cid, "RequestCorrection", move || {
            execute_request_correction(
                &store,
                &session_clone,
                &cmd_clone,
                allowed.as_ref(),
                payload,
            )
        })
        .await?;

    publish_command_and_extra_events(state, &receipt, &extra_cursors, newly_committed).await;
    Ok(receipt)
}

fn execute_request_correction(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    payload: RequestCorrectionPayload,
) -> Result<(CommandReceipt, bool, Vec<EventCursor>), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false, Vec::new()));
    }
    if payload.instructions.trim().is_empty() {
        return Err(invalid_cmd_arg(
            cid,
            "RequestCorrection exige instructions non vides",
        ));
    }
    if let Some(sid) = payload.step_id {
        ensure_matching_aggregate_id(cmd.aggregate_id, sid.as_uuid(), cid, "step_id")?;
    }
    let step_id = payload
        .step_id
        .unwrap_or_else(|| StepId::from_uuid(cmd.aggregate_id));
    if step_id.as_uuid().is_nil() {
        return Err(invalid_cmd_arg(
            cid,
            "RequestCorrection requiert un step_id valide",
        ));
    }

    let (actual_run_id, step_proj, _, _) = load_step_run_and_project(store, step_id, cid)?;
    ensure_entity_scope(allowed, cmd.project_id, Some(step_proj), Some(cid))?;
    if let Some(req_run_id) = payload.run_id
        && req_run_id != actual_run_id
    {
        return Err(invalid_cmd_arg(cid, "step incompatible avec run_id"));
    }
    verify_correction_evidence_ids(
        store,
        step_proj,
        actual_run_id,
        &payload.evidence_ids,
        gate.is_legacy_replay(),
        cid,
    )?;
    verify_correction_checkpoint(
        store,
        step_proj,
        actual_run_id,
        step_id,
        payload.checkpoint_id.as_deref(),
        cid,
    )?;

    if !gate.is_legacy_replay() {
        ensure_principal_registered_sync(store, session, cid)?;
    }
    let decision_id =
        deterministic_uuid("request-correction", session.actor_id.as_str(), cid).to_string();
    let reason = payload
        .reason
        .unwrap_or_else(|| payload.instructions.clone());
    let evidence_bundle_id = payload.evidence_ids.first().map(ToString::to_string);
    let wire_digest = gate.marker().map(|m| m.wire_digest.as_prefixed_str());
    let extra_payload = json!({
        "instructions": payload.instructions,
        "checkpoint_id": payload.checkpoint_id,
        "evidence_ids": payload.evidence_ids,
        "run_id": payload.run_id,
        "wire_digest_v2": wire_digest,
    });

    let commit = store
        .request_correction_with(
            RequestCorrectionRequest {
                command_id: cid,
                request_id: cmd.request_id,
                actor_id: session.actor_id.clone(),
                authority_generation: cmd.authority_generation,
                decision_id,
                step_id,
                expected_step_revision: cmd.expected_revision,
                decided_by_principal_id: session.actor_ref.clone(),
                owner_epoch: None,
                evidence_bundle_id,
                reason,
                payload: extra_payload,
            },
            &crate::scheduler_wakeup::HARNESS_PROGRESS_POLICY,
        )
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    let (receipt, newly_committed) =
        finish_cmd_with_marker(store, &gate, commit.receipt, commit.replayed)?;
    let extra_cursors = if newly_committed && !gate.is_legacy_replay() {
        commit.extra_event_cursors
    } else {
        Vec::new()
    };
    Ok((receipt, newly_committed, extra_cursors))
}

fn load_step_run_and_project(
    store: &UnleashStore,
    step_id: StepId,
    cid: CommandId,
) -> Result<(RunId, ProjectId, MissionId, Option<GoalId>), IpcError> {
    store
        .read_snapshot(|conn, _| {
            let row: Option<(String, String, String, Option<String>)> = conn
                .query_row(
                    "SELECT s.run_id, m.project_id, m.mission_id, m.goal_id
                       FROM step_instances s
                       JOIN workflow_runs wr ON wr.run_id = s.run_id
                       JOIN missions m ON m.mission_id = wr.mission_id
                      WHERE s.step_id = ?1",
                    [step_id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(StoreError::from_rusqlite)?;
            let Some((r_str, p_str, m_str, g_opt)) = row else {
                return Err(StoreError::NotFound("step".to_owned()));
            };
            Ok((
                r_str.parse()?,
                p_str.parse()?,
                m_str.parse()?,
                g_opt.map(|g| g.parse()).transpose()?,
            ))
        })
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))
}

struct EvidenceOwnershipMeta {
    availability: String,
    project_id: Option<String>,
    run_id: Option<String>,
    mission_id: Option<String>,
    goal_id: Option<String>,
}

fn load_evidence_ownership(
    store: &UnleashStore,
    evidence_id: &str,
    cid: CommandId,
) -> Result<EvidenceOwnershipMeta, IpcError> {
    let row = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT e.availability,
                        COALESCE(mr.project_id, ma.project_id, a.project_id, o.project_id),
                        COALESCE(e.run_id, a.run_id),
                        COALESCE(wr_e.mission_id, wr_a.mission_id),
                        COALESCE(mr.goal_id, ma.goal_id)
                   FROM evidence e
                   LEFT JOIN actions a ON a.action_id = e.action_id
                   LEFT JOIN workflow_runs wr_e ON wr_e.run_id = e.run_id
                   LEFT JOIN missions mr ON mr.mission_id = wr_e.mission_id
                   LEFT JOIN workflow_runs wr_a ON wr_a.run_id = a.run_id
                   LEFT JOIN missions ma ON ma.mission_id = wr_a.mission_id
                   LEFT JOIN object_records o ON o.object_hash = e.object_hash
                  WHERE e.evidence_id = ?1",
                [evidence_id],
                |r| {
                    Ok(EvidenceOwnershipMeta {
                        availability: r.get(0)?,
                        project_id: r.get(1)?,
                        run_id: r.get(2)?,
                        mission_id: r.get(3)?,
                        goal_id: r.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(StoreError::from_rusqlite)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    row.ok_or_else(|| hidden_or_not_found(Some(cid)))
}

fn verify_correction_evidence_ids(
    store: &UnleashStore,
    step_proj: ProjectId,
    actual_run_id: RunId,
    evidence_ids: &[unleash_domain::EvidenceId],
    is_legacy_replay: bool,
    cid: CommandId,
) -> Result<(), IpcError> {
    let proj_str = step_proj.to_string();
    let run_str = actual_run_id.to_string();
    for ev_id in evidence_ids {
        let meta = load_evidence_ownership(store, &ev_id.to_string(), cid)?;
        if meta.project_id.as_deref() != Some(proj_str.as_str()) {
            return Err(hidden_or_not_found(Some(cid)));
        }
        if !is_legacy_replay && meta.availability != "available" {
            return Err(store_error_to_ipc_error(
                &StoreError::EvidenceUnavailable("Preuve indisponible ou purgée".to_owned()),
                Some(cid),
            ));
        }
        if let Some(ev_run) = meta.run_id
            && ev_run != run_str
        {
            return Err(invalid_cmd_arg(
                cid,
                "Preuve incompatible avec le run de l'étape",
            ));
        }
    }
    Ok(())
}

fn verify_correction_checkpoint(
    store: &UnleashStore,
    step_proj: ProjectId,
    actual_run_id: RunId,
    step_id: StepId,
    checkpoint_id: Option<&str>,
    cid: CommandId,
) -> Result<(), IpcError> {
    let Some(cp_id) = checkpoint_id else {
        return Ok(());
    };
    if cp_id.trim().is_empty() {
        return Err(invalid_cmd_arg(cid, "checkpoint_id vide"));
    }
    let row: Option<(String, String, String)> = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT sc.run_id, sc.step_id, m.project_id
                   FROM supervision_checkpoints sc
                   JOIN workflow_runs wr ON wr.run_id = sc.run_id
                   JOIN missions m ON m.mission_id = wr.mission_id
                  WHERE sc.checkpoint_id = ?1",
                [cp_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    let Some((cp_run, cp_step, cp_proj)) = row else {
        return Err(hidden_or_not_found(Some(cid)));
    };
    if cp_proj != step_proj.to_string() {
        return Err(hidden_or_not_found(Some(cid)));
    }
    if cp_run != actual_run_id.to_string() || cp_step != step_id.to_string() {
        return Err(invalid_cmd_arg(
            cid,
            "checkpoint_id incompatible avec le run ou l'étape ciblée",
        ));
    }
    Ok(())
}

fn parse_closure_verdict(raw: &str, cid: CommandId) -> Result<ClosureVerdict, IpcError> {
    match raw {
        "accept" | "approved" => Ok(ClosureVerdict::Accept),
        "rework" => Ok(ClosureVerdict::Rework),
        "escalate" => Ok(ClosureVerdict::Escalate),
        "fail" => Ok(ClosureVerdict::Fail),
        _ => Err(invalid_cmd_arg(cid, "Verdict de décision inconnu")),
    }
}

fn parse_decision_subject_uuid(
    subject_id: Option<&str>,
    aggregate_id: Uuid,
    cid: CommandId,
    label: &str,
) -> Result<Uuid, IpcError> {
    let Some(raw) = subject_id else {
        if aggregate_id.is_nil() {
            return Err(invalid_cmd_arg(cid, format!("Identifiant {label} requis")));
        }
        return Ok(aggregate_id);
    };
    let parsed = parse_uuid_arg(raw, label, Some(cid))?;
    ensure_matching_aggregate_id(aggregate_id, parsed, cid, "subject_id")?;
    Ok(parsed)
}

struct ClosureSubjectMeta<'a> {
    subject_kind: &'static str,
    subject_id: String,
    project_id: ProjectId,
    owner_kind: &'a str,
    owner_user_id: Option<&'a str>,
    owner_agent_id: Option<AgentId>,
    policy: StoreCompletionPolicy,
}

struct DecisionCommonInputs<'a> {
    decision_id: Option<&'a str>,
    criteria_revision: Option<u64>,
    reviewed_revision: Option<u64>,
    owner_ref: Option<&'a str>,
    owner_epoch: Option<u64>,
    evidence_bundle_id: Option<&'a str>,
    reason: Option<&'a str>,
    confirmed_explicitly: Option<bool>,
    is_legacy_replay: bool,
}

struct ResolvedClosureInputs {
    criteria_revision: Revision,
    reviewed_revision: Revision,
    owner_epoch: u64,
    reason: String,
    human_override: bool,
    criteria_satisfied: bool,
}

fn verify_decision_owner_and_override(
    subject: &ClosureSubjectMeta<'_>,
    session_actor_ref: &str,
    claimed_owner_ref: Option<&str>,
    confirmed_explicitly: Option<bool>,
    cid: CommandId,
) -> Result<bool, IpcError> {
    if confirmed_explicitly == Some(false) {
        return Err(store_error_to_ipc_error(
            &StoreError::CapabilityDenied {
                reason: ReasonCode::DecisionAuthorityRequired,
                message: "Confirmation explicite refusée (confirmed_explicitly=false)".to_owned(),
            },
            Some(cid),
        ));
    }
    let actual_owner_ref = match subject.owner_kind {
        "user" => subject.owner_user_id.map(ToOwned::to_owned),
        "agent" => subject.owner_agent_id.map(|id| id.to_string()),
        _ => None,
    };
    if let Some(claimed) = claimed_owner_ref
        && actual_owner_ref.as_deref() != Some(claimed)
    {
        return Err(store_error_to_ipc_error(
            &StoreError::CapabilityDenied {
                reason: ReasonCode::DecisionAuthorityRequired,
                message: "Usurpation ou référence owner_ref invalide".to_owned(),
            },
            Some(cid),
        ));
    }
    if subject.owner_kind == "user" && subject.owner_user_id != Some(session_actor_ref) {
        return Err(store_error_to_ipc_error(
            &StoreError::CapabilityDenied {
                reason: ReasonCode::DecisionAuthorityRequired,
                message: "Seul le propriétaire humain authentifié peut enregistrer cette décision"
                    .to_owned(),
            },
            Some(cid),
        ));
    }
    Ok(subject.policy != StoreCompletionPolicy::Human && confirmed_explicitly == Some(true))
}

fn verify_decision_evidence_bundle(
    store: &UnleashStore,
    subject: &ClosureSubjectMeta<'_>,
    bundle_id: Option<&str>,
    is_legacy_replay: bool,
    cid: CommandId,
) -> Result<(), IpcError> {
    let Some(bid) = bundle_id else {
        return Ok(());
    };
    if bid.trim().is_empty() {
        return Err(invalid_cmd_arg(cid, "evidence_bundle_id vide"));
    }
    let meta = load_evidence_ownership(store, bid, cid)?;
    if meta.project_id.as_deref() != Some(subject.project_id.to_string().as_str()) {
        return Err(hidden_or_not_found(Some(cid)));
    }
    if !is_legacy_replay && meta.availability != "available" {
        return Err(store_error_to_ipc_error(
            &StoreError::EvidenceUnavailable("Bundle de preuves indisponible ou purgé".to_owned()),
            Some(cid),
        ));
    }
    if subject.subject_kind == "mission"
        && let Some(ev_mid) = meta.mission_id.as_deref()
        && ev_mid != subject.subject_id
    {
        return Err(invalid_cmd_arg(
            cid,
            "evidence_bundle_id incompatible avec la mission ciblée",
        ));
    }
    if subject.subject_kind == "goal"
        && meta.mission_id.is_some()
        && meta.goal_id.as_deref() != Some(subject.subject_id.as_str())
    {
        return Err(invalid_cmd_arg(
            cid,
            "evidence_bundle_id incompatible avec le goal ciblé",
        ));
    }
    Ok(())
}

fn prepare_closure_inputs(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    subject: &ClosureSubjectMeta<'_>,
    common: &DecisionCommonInputs<'_>,
) -> Result<ResolvedClosureInputs, IpcError> {
    let cid = cmd.command_id;
    ensure_entity_scope(allowed, cmd.project_id, Some(subject.project_id), Some(cid))?;
    if common.decision_id.is_some_and(|d| d.trim().is_empty()) {
        return Err(invalid_cmd_arg(cid, "decision_id vide"));
    }
    let human_override = verify_decision_owner_and_override(
        subject,
        &session.actor_ref,
        common.owner_ref,
        common.confirmed_explicitly,
        cid,
    )?;
    verify_decision_evidence_bundle(
        store,
        subject,
        common.evidence_bundle_id,
        common.is_legacy_replay,
        cid,
    )?;
    let criteria_satisfied = if subject.policy == StoreCompletionPolicy::Mechanical {
        !has_failed_runs_for_subject(store, subject.subject_kind, &subject.subject_id, cid)?
    } else {
        true
    };
    let default_reason = if subject.subject_kind == "goal" {
        "Décision de goal enregistrée via IPC"
    } else {
        "Décision de mission enregistrée via IPC"
    };
    Ok(ResolvedClosureInputs {
        criteria_revision: common
            .criteria_revision
            .map_or(cmd.expected_revision, Revision::new),
        reviewed_revision: common
            .reviewed_revision
            .map_or(cmd.expected_revision, Revision::new),
        owner_epoch: common.owner_epoch.unwrap_or(0),
        reason: common
            .reason
            .map_or_else(|| String::from(default_reason), ToOwned::to_owned),
        human_override,
        criteria_satisfied,
    })
}

async fn handle_record_goal_decision(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: RecordGoalDecisionPayload =
        decode_command_payload(cmd, "Payload RecordGoalDecision invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed, extra_cursors) =
        run_blocking_cmd(cid, "RecordGoalDecision", move || {
            execute_record_goal_decision(
                &store,
                &session_clone,
                &cmd_clone,
                allowed.as_ref(),
                payload,
            )
        })
        .await?;

    publish_command_and_extra_events(state, &receipt, &extra_cursors, newly_committed).await;
    Ok(receipt)
}

fn execute_record_goal_decision(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    payload: RecordGoalDecisionPayload,
) -> Result<(CommandReceipt, bool, Vec<EventCursor>), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false, Vec::new()));
    }
    let verdict = parse_closure_verdict(&payload.verdict, cid)?;
    let goal_uuid =
        parse_decision_subject_uuid(payload.subject_id.as_deref(), cmd.aggregate_id, cid, "goal")?;
    let goal_id = GoalId::from_uuid(goal_uuid);
    let goal = store
        .get_goal(goal_id)
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?
        .value;
    let subject = ClosureSubjectMeta {
        subject_kind: "goal",
        subject_id: goal_id.to_string(),
        project_id: goal.project_id,
        owner_kind: &goal.owner_kind,
        owner_user_id: goal.owner_user_id.as_deref(),
        owner_agent_id: goal.owner_agent_id,
        policy: goal.completion_policy,
    };
    let resolved = prepare_closure_inputs(
        store,
        session,
        cmd,
        allowed,
        &subject,
        &DecisionCommonInputs {
            decision_id: payload.decision_id.as_deref(),
            criteria_revision: payload.criteria_revision,
            reviewed_revision: payload.reviewed_revision,
            owner_ref: payload.owner_ref.as_deref(),
            owner_epoch: payload.owner_epoch,
            evidence_bundle_id: payload.evidence_bundle_id.as_deref(),
            reason: payload.reason.as_deref(),
            confirmed_explicitly: payload.confirmed_explicitly,
            is_legacy_replay: gate.is_legacy_replay(),
        },
    )?;

    if !gate.is_legacy_replay() {
        ensure_principal_registered_sync(store, session, cid)?;
    }
    let res = store
        .record_goal_decision_with(
            RecordGoalDecisionRequest {
                actor_id: session.actor_id.clone(),
                command_id: cid,
                request_id: cmd.request_id,
                authority_generation: cmd.authority_generation,
                goal_id,
                expected_revision: cmd.expected_revision,
                criteria_revision: resolved.criteria_revision,
                reviewed_revision: resolved.reviewed_revision,
                owner_epoch: resolved.owner_epoch,
                verdict,
                criteria_satisfied: resolved.criteria_satisfied,
                evidence_bundle_id: payload.evidence_bundle_id,
                decided_by_principal_id: session.actor_ref.clone(),
                human_override: resolved.human_override,
                reason: resolved.reason,
            },
            validate_closure_with_harness,
        )
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    let extra_cursors = res.extra_event_cursors;
    let (receipt, newly_committed) =
        finish_cmd_with_marker(store, &gate, res.receipt, res.replayed)?;
    Ok((receipt, newly_committed, extra_cursors))
}

async fn handle_record_mission_decision(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: RecordMissionDecisionPayload =
        decode_command_payload(cmd, "Payload RecordMissionDecision invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed, extra_cursors) =
        run_blocking_cmd(cid, "RecordMissionDecision", move || {
            execute_record_mission_decision(
                &store,
                &session_clone,
                &cmd_clone,
                allowed.as_ref(),
                payload,
            )
        })
        .await?;

    publish_command_and_extra_events(state, &receipt, &extra_cursors, newly_committed).await;
    Ok(receipt)
}

fn execute_record_mission_decision(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    payload: RecordMissionDecisionPayload,
) -> Result<(CommandReceipt, bool, Vec<EventCursor>), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false, Vec::new()));
    }
    let verdict = parse_closure_verdict(&payload.verdict, cid)?;
    let mission_uuid = parse_decision_subject_uuid(
        payload.subject_id.as_deref(),
        cmd.aggregate_id,
        cid,
        "mission",
    )?;
    let mission_id = MissionId::from_uuid(mission_uuid);
    let mission = store
        .get_mission(mission_id)
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?
        .value;
    let subject = ClosureSubjectMeta {
        subject_kind: "mission",
        subject_id: mission_id.to_string(),
        project_id: mission.project_id,
        owner_kind: &mission.owner_kind,
        owner_user_id: mission.owner_user_id.as_deref(),
        owner_agent_id: mission.owner_agent_id,
        policy: mission.completion_policy,
    };
    let resolved = prepare_closure_inputs(
        store,
        session,
        cmd,
        allowed,
        &subject,
        &DecisionCommonInputs {
            decision_id: payload.decision_id.as_deref(),
            criteria_revision: payload.criteria_revision,
            reviewed_revision: payload.reviewed_revision,
            owner_ref: payload.owner_ref.as_deref(),
            owner_epoch: payload.owner_epoch,
            evidence_bundle_id: payload.evidence_bundle_id.as_deref(),
            reason: payload.reason.as_deref(),
            confirmed_explicitly: payload.confirmed_explicitly,
            is_legacy_replay: gate.is_legacy_replay(),
        },
    )?;

    if !gate.is_legacy_replay() {
        ensure_principal_registered_sync(store, session, cid)?;
    }
    let res = store
        .record_mission_decision_with(
            RecordMissionDecisionRequest {
                actor_id: session.actor_id.clone(),
                command_id: cid,
                request_id: cmd.request_id,
                authority_generation: cmd.authority_generation,
                mission_id,
                expected_revision: cmd.expected_revision,
                criteria_revision: resolved.criteria_revision,
                reviewed_revision: resolved.reviewed_revision,
                owner_epoch: resolved.owner_epoch,
                verdict,
                criteria_satisfied: resolved.criteria_satisfied,
                evidence_bundle_id: payload.evidence_bundle_id,
                decided_by_principal_id: session.actor_ref.clone(),
                human_override: resolved.human_override,
                reason: resolved.reason,
            },
            validate_closure_with_harness,
        )
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    let extra_cursors = res.extra_event_cursors;
    let (receipt, newly_committed) =
        finish_cmd_with_marker(store, &gate, res.receipt, res.replayed)?;
    Ok((receipt, newly_committed, extra_cursors))
}

fn has_failed_runs_for_subject(
    store: &UnleashStore,
    subject_kind: &str,
    subject_id: &str,
    cid: CommandId,
) -> Result<bool, IpcError> {
    let sql = if subject_kind == "goal" {
        "SELECT EXISTS(
            SELECT 1 FROM workflow_runs r
              JOIN missions m ON m.mission_id = r.mission_id
             WHERE m.goal_id = ?1 AND r.state = 'failed'
        )"
    } else {
        "SELECT EXISTS(
            SELECT 1 FROM workflow_runs
             WHERE mission_id = ?1 AND state = 'failed'
        )"
    };
    store
        .read_snapshot(|conn, _| {
            conn.query_row(sql, [subject_id], |r| r.get(0))
                .map_err(StoreError::from_rusqlite)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

fn resolve_guided_model_policy(
    mode: Option<&str>,
    requested_policy: Option<ModelPolicy>,
    default_policy: GuidedModelPolicy,
    cid: CommandId,
) -> Result<GuidedModelPolicy, IpcError> {
    let resolved_by_mode = match mode {
        None => None,
        Some("forbidden" | "replay_forbidden" | "replay") => Some(GuidedModelPolicy::Forbidden),
        Some("supervised" | "allowed_bounded" | "dev_workflow" | "development") => {
            Some(GuidedModelPolicy::AllowedBounded)
        }
        Some(_) => {
            return Err(invalid_cmd_arg(cid, "mode guided_setup inconnu"));
        }
    };
    let explicit_policy = requested_policy.map(|policy| match policy {
        ModelPolicy::Forbidden => GuidedModelPolicy::Forbidden,
        ModelPolicy::AllowedBounded => GuidedModelPolicy::AllowedBounded,
    });
    if let (Some(mp), Some(ep)) = (resolved_by_mode, explicit_policy)
        && mp != ep
    {
        return Err(store_error_to_ipc_error(
            &StoreError::ContractViolation {
                reason: Some(ReasonCode::AutomationModePolicyMismatch),
                message: "mode et model_policy incompatibles dans guided_setup".to_owned(),
            },
            Some(cid),
        ));
    }
    Ok(explicit_policy
        .or(resolved_by_mode)
        .unwrap_or(default_policy))
}

async fn handle_create_guided_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: CreateGuidedSetupDraftPayload =
        decode_command_payload(cmd, "Payload CreateGuidedSetupDraft invalide")?;
    let store = Arc::clone(&state.store);
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = run_blocking_cmd(cid, "CreateGuidedSetupDraft", move || {
        execute_create_guided_draft(&store, &session_clone, &cmd_clone, payload)
    })
    .await?;

    publish_command_events(state, &receipt, 1, newly_committed, false).await;
    Ok(receipt)
}

fn execute_create_guided_draft(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    payload: CreateGuidedSetupDraftPayload,
) -> Result<(CommandReceipt, bool), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false));
    }
    if cmd.expected_revision != Revision::INITIAL {
        return Err(store_error_to_ipc_error(
            &StoreError::RevisionConflict {
                current_revision: Revision::INITIAL,
                expected_revision: cmd.expected_revision,
                command_id: Some(cid),
            },
            Some(cid),
        ));
    }
    let (template_version_id, default_title, document) =
        resolve_guided_template_and_doc(store, payload, cid)?;
    let draft_id = (!cmd.aggregate_id.is_nil()).then(|| DraftId::from_uuid(cmd.aggregate_id));

    let res = store
        .create_guided_setup_draft(CreateGuidedSetupDraftRequest {
            actor_id: session.actor_id.clone(),
            command_id: cid,
            request_id: cmd.request_id,
            authority_generation: cmd.authority_generation,
            draft_id,
            name: default_title,
            project_id: cmd.project_id,
            template_version_id,
            document,
        })
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    finish_cmd_with_marker(store, &gate, res.receipt, res.replayed)
}

fn resolve_guided_template_and_doc(
    store: &UnleashStore,
    payload: CreateGuidedSetupDraftPayload,
    cid: CommandId,
) -> Result<(String, String, GuidedSetupDocument), IpcError> {
    let template_ref = payload
        .template_version_id
        .unwrap_or_else(|| payload.template_id.clone());
    let catalog = store
        .list_guided_templates(StoreListGuidedTemplatesQuery {
            model_policy: None,
            limit: Some(20),
            offset: Some(0),
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
    let tpl = catalog
        .value
        .items
        .into_iter()
        .find(|t| t.template_version_id == template_ref || t.template_id == template_ref)
        .ok_or_else(|| invalid_cmd_arg(cid, "template guidé inconnu"))?;
    if tpl.template_id != payload.template_id {
        return Err(invalid_cmd_arg(
            cid,
            "template_id incompatible avec template_version_id",
        ));
    }
    if let Some(expected_digest) = payload.template_digest
        && tpl.digest != expected_digest
    {
        return Err(store_error_to_ipc_error(
            &StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "template_digest ne correspond pas au catalogue courant".to_owned(),
            },
            Some(cid),
        ));
    }

    let model_policy = resolve_guided_model_policy(
        payload.mode.as_deref(),
        payload.model_policy,
        tpl.default_model_policy,
        cid,
    )?;
    let completion_policy = match model_policy {
        GuidedModelPolicy::Forbidden => StoreCompletionPolicy::Mechanical,
        GuidedModelPolicy::AllowedBounded => tpl.default_completion_policy,
    };
    let name = payload.name.unwrap_or(tpl.title);
    let doc = GuidedSetupDocument {
        goal_title: payload.goal.unwrap_or_default(),
        goal_criteria: payload.completion_criteria,
        sources: payload.sources,
        parameters: Value::Object(payload.parameters.unwrap_or_default()),
        model_policy,
        completion_policy,
        provider_profile_ref: payload.provider_profile_ref,
        budget_limit_micros: payload.budget_micros,
        policy_refs: payload.policy_refs,
        universal_llm_judge_requested: false,
        source_draft_id: None,
    };
    Ok((tpl.template_version_id, name, doc))
}

async fn handle_save_guided_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: SaveGuidedSetupDraftPayload =
        decode_command_payload(cmd, "Payload SaveGuidedSetupDraft invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = run_blocking_cmd(cid, "SaveGuidedSetupDraft", move || {
        execute_save_guided_draft(
            &store,
            &session_clone,
            &cmd_clone,
            allowed.as_ref(),
            payload,
        )
    })
    .await?;

    publish_command_events(state, &receipt, 1, newly_committed, false).await;
    Ok(receipt)
}

fn execute_save_guided_draft(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    payload: SaveGuidedSetupDraftPayload,
) -> Result<(CommandReceipt, bool), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false));
    }
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd_arg(
            cid,
            "SaveGuidedSetupDraft requiert aggregate_id non nul",
        ));
    }
    let draft_id = DraftId::from_uuid(cmd.aggregate_id);
    let detail = store
        .get_guided_setup_draft(draft_id)
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    ensure_entity_scope(
        allowed,
        cmd.project_id,
        detail.value.draft.project_id,
        Some(cid),
    )?;
    let (next_name, doc) =
        merge_guided_setup_document(detail.value.document, payload, &cmd.payload, cid)?;

    let res = store
        .save_guided_setup_draft(SaveGuidedSetupDraftRequest {
            actor_id: session.actor_id.clone(),
            command_id: cid,
            request_id: cmd.request_id,
            authority_generation: cmd.authority_generation,
            draft_id,
            expected_revision: cmd.expected_revision,
            name: next_name,
            project_id: cmd.project_id,
            document: doc,
        })
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    finish_cmd_with_marker(store, &gate, res.receipt, res.replayed)
}

fn merge_guided_setup_document(
    mut doc: GuidedSetupDocument,
    payload: SaveGuidedSetupDraftPayload,
    raw_payload: &serde_json::Map<String, Value>,
    cid: CommandId,
) -> Result<(Option<String>, GuidedSetupDocument), IpcError> {
    if let Some(goal) = payload.goal {
        doc.goal_title = goal;
    } else if raw_payload.get("goal").is_some_and(Value::is_null) {
        doc.goal_title.clear();
    }
    if let Some(criteria) = payload.completion_criteria {
        doc.goal_criteria = criteria;
    } else if raw_payload
        .get("completion_criteria")
        .is_some_and(Value::is_null)
    {
        doc.goal_criteria.clear();
    }
    if let Some(sources) = payload.sources {
        doc.sources = sources;
    } else if raw_payload.get("sources").is_some_and(Value::is_null) {
        doc.sources.clear();
    }
    if let Some(params) = payload.parameters {
        doc.parameters = Value::Object(params);
    } else if raw_payload.get("parameters").is_some_and(Value::is_null) {
        doc.parameters = Value::Object(serde_json::Map::new());
    }
    if payload.mode.is_some() || payload.model_policy.is_some() {
        doc.model_policy = resolve_guided_model_policy(
            payload.mode.as_deref(),
            payload.model_policy,
            doc.model_policy,
            cid,
        )?;
    }
    if let Some(pref) = payload.provider_profile_ref {
        let trimmed = pref.trim();
        doc.provider_profile_ref = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
    } else if raw_payload
        .get("provider_profile_ref")
        .is_some_and(Value::is_null)
    {
        doc.provider_profile_ref = None;
    }
    if let Some(budget) = payload.budget_micros {
        doc.budget_limit_micros = Some(budget);
    } else if raw_payload.get("budget_micros").is_some_and(Value::is_null) {
        doc.budget_limit_micros = None;
    }
    if let Some(policy_refs) = payload.policy_refs {
        doc.policy_refs = policy_refs;
    } else if raw_payload.get("policy_refs").is_some_and(Value::is_null) {
        doc.policy_refs.clear();
    }
    let next_name = if raw_payload.get("name").is_some_and(Value::is_null) {
        Some(String::new())
    } else {
        payload.name
    };
    Ok((next_name, doc))
}

async fn handle_validate_guided_setup(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: ValidateGuidedSetupPayload =
        decode_command_payload(cmd, "Payload ValidateGuidedSetup invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = run_blocking_cmd(cid, "ValidateGuidedSetup", move || {
        execute_validate_guided_setup(
            &store,
            &session_clone,
            &cmd_clone,
            allowed.as_ref(),
            &payload,
        )
    })
    .await?;

    publish_command_events(state, &receipt, 1, newly_committed, false).await;
    Ok(receipt)
}

fn execute_validate_guided_setup(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    payload: &ValidateGuidedSetupPayload,
) -> Result<(CommandReceipt, bool), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false));
    }
    let draft_id = parse_draft_id_arg(payload.draft_id.as_deref(), cmd.aggregate_id, cid)?;
    let detail = store
        .get_guided_setup_draft(draft_id)
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    ensure_entity_scope(
        allowed,
        cmd.project_id,
        detail.value.draft.project_id,
        Some(cid),
    )?;
    if let Some(ref tv) = payload.template_version_id
        && *tv != detail.value.draft.template_version_id
    {
        return Err(invalid_cmd_arg(
            cid,
            "template_version_id incompatible avec le brouillon",
        ));
    }
    if let Some(ref tid) = payload.template_id
        && detail.value.draft.template_version_id != *tid
        && !detail
            .value
            .draft
            .template_version_id
            .starts_with(&format!("{tid}@"))
    {
        return Err(invalid_cmd_arg(
            cid,
            "template_id incompatible avec le brouillon",
        ));
    }
    if let Some(expected_cat) = payload.catalogue_digest {
        let page = store
            .list_guided_templates(StoreListGuidedTemplatesQuery {
                model_policy: None,
                limit: Some(20),
                offset: Some(0),
            })
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        if page.value.catalogue_digest != expected_cat {
            return Err(store_error_to_ipc_error(
                &StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: "catalogue_digest ne correspond pas au catalogue courant".to_owned(),
                },
                Some(cid),
            ));
        }
    }

    let res = store
        .validate_guided_setup(ValidateGuidedSetupRequest {
            actor_id: session.actor_id.clone(),
            command_id: cid,
            request_id: cmd.request_id,
            authority_generation: cmd.authority_generation,
            draft_id,
            expected_revision: cmd.expected_revision,
        })
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    finish_cmd_with_marker(store, &gate, res.receipt, res.replayed)
}

fn parse_draft_id_arg(
    raw_opt: Option<&str>,
    aggregate_id: Uuid,
    cid: CommandId,
) -> Result<DraftId, IpcError> {
    let Some(raw) = raw_opt else {
        if aggregate_id.is_nil() {
            return Err(invalid_cmd_arg(cid, "draft_id nul interdit"));
        }
        return Ok(DraftId::from_uuid(aggregate_id));
    };
    let parsed = parse_uuid_arg(raw, "draft_id", Some(cid))?;
    ensure_matching_aggregate_id(aggregate_id, parsed, cid, "draft_id")?;
    Ok(DraftId::from_uuid(parsed))
}

async fn handle_apply_guided_setup(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let payload: ApplyGuidedSetupPayload =
        decode_command_payload(cmd, "Payload ApplyGuidedSetup invalide")?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let session_clone = session.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = run_blocking_cmd(cid, "ApplyGuidedSetup", move || {
        execute_apply_guided_setup(
            &store,
            &session_clone,
            &cmd_clone,
            allowed.as_ref(),
            &payload,
        )
    })
    .await?;

    publish_command_events(state, &receipt, 1, newly_committed, false).await;
    Ok(receipt)
}

fn execute_apply_guided_setup(
    store: &UnleashStore,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
    payload: &ApplyGuidedSetupPayload,
) -> Result<(CommandReceipt, bool), IpcError> {
    let cid = cmd.command_id;
    let gate = begin_command_execution(store, session, cmd)?;
    if let CommandExecutionGate::Replay(receipt) = gate {
        return Ok((receipt, false));
    }
    let draft_id = parse_draft_id_arg(payload.draft_id.as_deref(), cmd.aggregate_id, cid)?;
    if let Some(dr) = payload.draft_revision
        && dr != cmd.expected_revision.as_u64()
    {
        return Err(invalid_cmd_arg(
            cid,
            "draft_revision incohérente avec expected_revision",
        ));
    }

    let detail = store
        .get_guided_setup_draft(draft_id)
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    ensure_entity_scope(
        allowed,
        cmd.project_id,
        detail.value.draft.project_id,
        Some(cid),
    )?;

    let validation_id_raw = payload.validation_id.as_deref().ok_or_else(|| {
        store_error_to_ipc_error(
            &StoreError::ContractViolation {
                reason: Some(ReasonCode::ValidationMissing),
                message: "validation_id obligatoire pour ApplyGuidedSetup".to_owned(),
            },
            Some(cid),
        )
    })?;
    let validation_id = parse_uuid_arg(validation_id_raw, "validation_id", Some(cid))?;
    let preview_digest = payload
        .preview_digest
        .ok_or_else(|| invalid_cmd_arg(cid, "preview_digest obligatoire pour ApplyGuidedSetup"))?;

    verify_guided_apply_payload(&detail.value, payload, gate.is_legacy_replay(), cid)?;
    verify_apply_validation_scope(store, allowed, cmd.project_id, draft_id, validation_id, cid)?;

    if !gate.is_legacy_replay() {
        ensure_principal_registered_sync(store, session, cid)?;
    }
    let res = store
        .apply_guided_setup(ApplyGuidedSetupRequest {
            actor_id: session.actor_id.clone(),
            command_id: cid,
            request_id: cmd.request_id,
            authority_generation: cmd.authority_generation,
            draft_id,
            expected_revision: cmd.expected_revision,
            validation_id,
            preview_digest,
            applied_by_principal_id: session.actor_ref.clone(),
        })
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
    finish_cmd_with_marker(store, &gate, res.receipt, res.replayed)
}

fn verify_apply_validation_scope(
    store: &UnleashStore,
    allowed: Option<&HashSet<ProjectId>>,
    cmd_project: Option<ProjectId>,
    draft_id: DraftId,
    validation_id: Uuid,
    cid: CommandId,
) -> Result<(), IpcError> {
    let val = store
        .get_guided_setup_validation(validation_id)
        .map_err(|e| map_store_or_hidden(&e, Some(cid)))?
        .value;
    if val.draft_id != draft_id {
        let other_draft = store
            .get_guided_setup_draft(val.draft_id)
            .map_err(|e| map_store_or_hidden(&e, Some(cid)))?;
        ensure_entity_scope(
            allowed,
            cmd_project,
            other_draft.value.draft.project_id,
            Some(cid),
        )?;
        return Err(store_error_to_ipc_error(
            &StoreError::ContractViolation {
                reason: Some(ReasonCode::ValidationMissing),
                message: "validation_id ne correspond pas au brouillon ciblé".to_owned(),
            },
            Some(cid),
        ));
    }
    Ok(())
}

fn verify_guided_apply_payload(
    detail: &GuidedSetupDraftDetail,
    payload: &ApplyGuidedSetupPayload,
    is_legacy_replay: bool,
    cid: CommandId,
) -> Result<(), IpcError> {
    if let Some(ref tid) = payload.template_id
        && detail.draft.template_version_id != *tid
        && !detail
            .draft
            .template_version_id
            .starts_with(&format!("{tid}@"))
    {
        return Err(invalid_cmd_arg(
            cid,
            "template_id incompatible avec le brouillon",
        ));
    }
    if !is_legacy_replay
        && let Some(ch) = payload.content_hash
        && detail.draft.content_hash != ch
    {
        return Err(store_error_to_ipc_error(
            &StoreError::ContractViolation {
                reason: Some(ReasonCode::AppliedDraftConflict),
                message: "content_hash ne correspond pas au brouillon courant".to_owned(),
            },
            Some(cid),
        ));
    }
    if let Some(ref mp) = payload.model_policy
        && mp != detail.document.model_policy.as_str()
    {
        return Err(store_error_to_ipc_error(
            &StoreError::ContractViolation {
                reason: Some(ReasonCode::AutomationModePolicyMismatch),
                message: "model_policy incompatible avec le brouillon".to_owned(),
            },
            Some(cid),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use chrono::Utc;
    use unleash_domain::{AuthorityGeneration, RequestId};
    use unleash_protocol::ProtocolVersion;
    use unleash_store::{CutpointObserver, StoreConfig, StoreCutpoint};
    use unleash_testkit::local_test_dir;

    use super::*;

    #[test]
    fn t_chat_attachment_projection_reads_existing_and_exact_records()
    -> Result<(), serde_json::Error> {
        let digest = Sha256Digest::from_bytes(b"attachment fixture").as_prefixed_str();
        let stored = json!([
            {"kind":"workflow_version", "target_ref":"workflow:old", "label":digest},
            {"kind":"evidence", "target_ref":"report:old", "label":"2"},
            {"kind":"workflow_version", "target_ref":"workflow:new", "label":"",
                "version":"7", "digest":digest},
        ]);
        let attachments: Vec<MessageAttachment> = serde_json::from_value(stored.clone())?;
        assert_eq!(serde_json::to_value(&attachments)?, stored);
        let message = project_message(ConversationMessageRecord {
            message_id: Uuid::from_u128(1),
            conversation_id: Uuid::from_u128(2),
            sender_principal_id: String::from("uid:0"),
            recipient_agent_id: None,
            audience: StoreMessageAudience::Project,
            body_text: String::from("Références persistées"),
            attachments,
            visible_to_n2: false,
            needs_processing: false,
            scheduled_invocation_id: None,
            causation_event_id: None,
            command_receipt_id: None,
            created_at_ms: unleash_domain::TimestampMs::new(1),
        });
        assert_eq!(
            serde_json::to_value(message.attachments)?,
            json!([
                {"kind":"workflow_version", "id":"workflow:old", "digest":digest},
                {"kind":"evidence", "id":"report:old", "version":"2"},
                {"kind":"workflow_version", "id":"workflow:new", "version":"7", "digest":digest},
            ])
        );
        Ok(())
    }

    #[derive(Debug)]
    struct FailOnPrepPinCutpoint(AtomicBool);

    impl CutpointObserver for FailOnPrepPinCutpoint {
        fn hit(&self, cutpoint: StoreCutpoint) -> Result<(), StoreError> {
            if cutpoint == StoreCutpoint::C10aAfterPrepPin && self.0.load(Ordering::SeqCst) {
                return Err(StoreError::CutpointInjected {
                    cutpoint: String::from("C10aAfterPrepPin"),
                    message: String::from("panne simulée après TX1"),
                });
            }
            Ok(())
        }
    }

    fn count_live_wire_markers(
        store: &UnleashStore,
        receipt_id: ReceiptId,
    ) -> Result<i64, Box<dyn std::error::Error>> {
        let count = store.read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT COUNT(*)
                   FROM object_references
                  WHERE owner_kind = 'command_receipt'
                    AND owner_id = ?1
                    AND source_field = 'wire_digest_v2'
                    AND state = 'live'",
                [receipt_id.to_string()],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)
        })?;
        Ok(count)
    }

    fn make_envelope(cid: u128, title: &str) -> CommandEnvelope {
        let mut payload = Map::new();
        payload.insert(String::from("title"), Value::String(String::from(title)));
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(cid.saturating_add(1)),
            command_id: CommandId::from_u128(cid),
            authority_generation: AuthorityGeneration::from_u128(1),
            actor_ref: None,
            project_id: None,
            aggregate_id: Uuid::from_u128(cid.saturating_add(2)),
            expected_revision: Revision::INITIAL,
            command_type: String::from("CreateGoal"),
            payload,
        }
    }

    fn make_receipt(cid: u128, rid: u128) -> CommandReceipt {
        CommandReceipt {
            receipt_id: ReceiptId::from_u128(rid),
            command_id: CommandId::from_u128(cid),
            accepted_at: Utc::now(),
            aggregate_id: Uuid::from_u128(cid.saturating_add(2)),
            new_revision: Revision::new(1),
            operation_id: None,
            state: ReceiptState::Completed,
            event_cursor: zero_cursor(),
            result_ref: Some(format!("goal:{}", Uuid::from_u128(cid.saturating_add(2)))),
        }
    }

    fn ipc_err_box(err: &IpcError) -> Box<dyn std::error::Error> {
        format!("IpcError({:?}, {})", err.code, err.message).into()
    }

    #[test]
    fn finish_cmd_with_marker_handles_races_post_commit_error_and_ro_recovery()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = local_test_dir("mconv-finish-marker")?;
        let cutpoint = Arc::new(FailOnPrepPinCutpoint(AtomicBool::new(false)));
        let mut cfg = StoreConfig::new(dir.path());
        cfg.cutpoints = Arc::clone(&cutpoint) as Arc<dyn CutpointObserver>;
        let store = UnleashStore::open(cfg)?;

        let env_1 = make_envelope(0x4b01_0001, "Alpha");
        let env_1_diff = make_envelope(0x4b01_0001, "Beta");
        let m_1 = compute_wire_marker(&env_1).map_err(|e| ipc_err_box(&e))?;
        let m_1_diff = compute_wire_marker(&env_1_diff).map_err(|e| ipc_err_box(&e))?;
        let r_1 = make_receipt(0x4b01_0001, 0x4b02_0001);

        // 1. Premier commit (`replayed=false`) : écrit 1 référence CAS `wire_digest_v2`.
        let (out_r, newly) = finish_cmd_with_marker(
            &store,
            &CommandExecutionGate::ProceedNew(m_1),
            r_1.clone(),
            false,
        )
        .map_err(|e| ipc_err_box(&e))?;
        assert_eq!(out_r.receipt_id, r_1.receipt_id);
        assert!(newly);
        assert_eq!(count_live_wire_markers(&store, r_1.receipt_id)?, 1);

        // 2. Course concurrente (`replayed=true`, même marqueur) : 0 seconde écriture, renvoie Ok(_, false).
        let m_1_same = compute_wire_marker(&env_1).map_err(|e| ipc_err_box(&e))?;
        let (replay_r, replay_newly) = finish_cmd_with_marker(
            &store,
            &CommandExecutionGate::ProceedNew(m_1_same),
            r_1.clone(),
            true,
        )
        .map_err(|e| ipc_err_box(&e))?;
        assert_eq!(replay_r.receipt_id, r_1.receipt_id);
        assert!(!replay_newly);
        assert_eq!(count_live_wire_markers(&store, r_1.receipt_id)?, 1);

        // 3. Course concurrente (`replayed=true`, marqueur discordant) : IdempotencyConflict strict.
        let Err(conflict_err) = finish_cmd_with_marker(
            &store,
            &CommandExecutionGate::ProceedNew(m_1_diff),
            r_1.clone(),
            true,
        ) else {
            return Err("IdempotencyConflict attendu sur course discordante".into());
        };
        assert_eq!(conflict_err.code, ErrorCode::IdempotencyConflict);

        // 4. Échec `persist_wire_marker` après commit TX1 (`replayed=false`) : reçu + événement préservés.
        cutpoint.0.store(true, Ordering::SeqCst);
        let env_2 = make_envelope(0x4b01_0002, "Gamma");
        let m_2 = compute_wire_marker(&env_2).map_err(|e| ipc_err_box(&e))?;
        let r_2 = make_receipt(0x4b01_0002, 0x4b02_0002);
        let (out_2, newly_2) = finish_cmd_with_marker(
            &store,
            &CommandExecutionGate::ProceedNew(m_2),
            r_2.clone(),
            false,
        )
        .map_err(|e| ipc_err_box(&e))?;
        cutpoint.0.store(false, Ordering::SeqCst);
        assert_eq!(out_2.receipt_id, r_2.receipt_id);
        assert!(newly_2);
        assert_eq!(count_live_wire_markers(&store, r_2.receipt_id)?, 0);

        // 5. Chemin `ProceedLegacyReplay` : jamais d'écriture CAS même en mode Ready.
        let r_legacy = make_receipt(0x4b01_0003, 0x4b02_0003);
        let (_, legacy_newly) = finish_cmd_with_marker(
            &store,
            &CommandExecutionGate::ProceedLegacyReplay,
            r_legacy.clone(),
            true,
        )
        .map_err(|e| ipc_err_box(&e))?;
        assert!(!legacy_newly);
        assert_eq!(count_live_wire_markers(&store, r_legacy.receipt_id)?, 0);

        // 6. `ReadOnlyRecovery` survenu entre `begin_command_execution` et `finish_cmd_with_marker` : 0 écriture CAS.
        store.enter_read_only_recovery()?;
        let env_4 = make_envelope(0x4b01_0004, "Delta");
        let m_4 = compute_wire_marker(&env_4).map_err(|e| ipc_err_box(&e))?;
        let r_4 = make_receipt(0x4b01_0004, 0x4b02_0004);
        let (out_4, newly_4) = finish_cmd_with_marker(
            &store,
            &CommandExecutionGate::ProceedNew(m_4),
            r_4.clone(),
            false,
        )
        .map_err(|e| ipc_err_box(&e))?;
        assert_eq!(out_4.receipt_id, r_4.receipt_id);
        assert!(newly_4);
        assert_eq!(count_live_wire_markers(&store, r_4.receipt_id)?, 0);

        store.shutdown()?;
        Ok(())
    }

    fn gui_002_test_session() -> Result<AuthenticatedSession, Box<dyn std::error::Error>> {
        use crate::auth::Capability;
        use unleash_domain::ActorId;
        use unleash_platform::PeerCredentials;
        use unleash_protocol::ClientKind;

        let mut caps = HashSet::new();
        caps.insert(Capability::Administer);
        caps.insert(Capability::ManageMissions);
        Ok(AuthenticatedSession {
            peer_creds: PeerCredentials {
                uid: 1000,
                gid: 1000,
                pid: Some(42),
            },
            client_kind: ClientKind::Gui,
            actor_ref: String::from("user:gui-002"),
            actor_id: ActorId::new("user:gui-002")?,
            capabilities: caps,
            allowed_projects: None,
        })
    }

    fn create_populated_guided_draft_step(
        store: &UnleashStore,
        session: &AuthenticatedSession,
        auth_gen: unleash_domain::AuthorityGeneration,
        draft_uuid: Uuid,
    ) -> Result<DraftId, Box<dyn std::error::Error>> {
        let templates = store.list_guided_templates(StoreListGuidedTemplatesQuery {
            model_policy: None,
            limit: Some(20),
            offset: Some(0),
        })?;
        let template_id = templates
            .value
            .items
            .first()
            .ok_or("Aucun gabarit Q-20 disponible")?
            .template_id
            .clone();
        let create_cmd = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x6100_0002_0001),
            command_id: CommandId::from_u128(0x6100_0002_0002),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: draft_uuid,
            expected_revision: Revision::INITIAL,
            command_type: String::from("CreateGuidedSetupDraft"),
            payload: json!({
                "template_id": template_id,
                "name": "Brouillon initial",
                "goal": "Objectif initial",
                "completion_criteria": ["critere 1"],
                "sources": ["src/input.csv"],
                "parameters": { "join_key": "invoice_id" },
                "mode": "allowed_bounded",
                "provider_profile_ref": "prof.openai",
                "budget_micros": 250_000,
                "policy_refs": ["policy.alpha"]
            })
            .as_object()
            .cloned()
            .ok_or("objet JSON attendu")?,
        };
        let create_payload: CreateGuidedSetupDraftPayload =
            decode_command_payload(&create_cmd, "Create").map_err(|e| ipc_err_box(&e))?;
        let (create_receipt, _) =
            execute_create_guided_draft(store, session, &create_cmd, create_payload)
                .map_err(|e| ipc_err_box(&e))?;
        assert_eq!(create_receipt.new_revision, Revision::new(1));
        Ok(DraftId::from_uuid(draft_uuid))
    }

    fn save_guided_draft_step(
        store: &UnleashStore,
        session: &AuthenticatedSession,
        auth_gen: unleash_domain::AuthorityGeneration,
        draft_uuid: Uuid,
        expected_rev: u64,
        nonce: u128,
        payload_json: &Value,
    ) -> Result<CommandReceipt, Box<dyn std::error::Error>> {
        let cmd = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x6100_0002_0000 + nonce * 2 + 1),
            command_id: CommandId::from_u128(0x6100_0002_0000 + nonce * 2 + 2),
            authority_generation: auth_gen,
            actor_ref: None,
            project_id: None,
            aggregate_id: draft_uuid,
            expected_revision: Revision::new(expected_rev),
            command_type: String::from("SaveGuidedSetupDraft"),
            payload: payload_json
                .as_object()
                .cloned()
                .ok_or("objet JSON attendu")?,
        };
        let decoded: SaveGuidedSetupDraftPayload =
            decode_command_payload(&cmd, "Save").map_err(|e| ipc_err_box(&e))?;
        let (receipt, _) = execute_save_guided_draft(store, session, &cmd, None, decoded)
            .map_err(|e| ipc_err_box(&e))?;
        Ok(receipt)
    }

    #[test]
    fn t_gui_002_save_guided_draft_clears_optional_fields() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = local_test_dir("mconv-gui-002")?;
        let store = UnleashStore::open(StoreConfig::new(dir.path()))?;
        let auth_gen = store.daemon_state()?.authority_generation;
        let session = gui_002_test_session()?;

        let draft_uuid = Uuid::from_u128(0x6100_0002_0000_4000_8000_0000_0000_0001);
        let draft_id = create_populated_guided_draft_step(&store, &session, auth_gen, draft_uuid)?;
        let initial = store.get_guided_setup_draft(draft_id)?;
        assert_eq!(
            initial.value.document.provider_profile_ref.as_deref(),
            Some("prof.openai")
        );
        assert_eq!(initial.value.document.budget_limit_micros, Some(250_000));

        // Effacement explicite des champs optionnels persistés via SaveGuidedSetupDraft
        let clear_receipt = save_guided_draft_step(
            &store,
            &session,
            auth_gen,
            draft_uuid,
            1,
            1,
            &json!({
                "name": "",
                "goal": "",
                "completion_criteria": [],
                "sources": [],
                "parameters": {},
                "provider_profile_ref": null,
                "budget_micros": null,
                "policy_refs": []
            }),
        )?;
        assert_eq!(clear_receipt.new_revision, Revision::new(2));

        let after_clear = store.get_guided_setup_draft(draft_id)?;
        assert_eq!(after_clear.value.draft.name, "");
        assert!(after_clear.value.document.sources.is_empty());
        assert_eq!(after_clear.value.document.parameters, json!({}));
        assert_eq!(after_clear.value.document.provider_profile_ref, None);
        assert_eq!(after_clear.value.document.budget_limit_micros, None);
        assert!(after_clear.value.document.policy_refs.is_empty());

        // Réalimentation puis effacement via chaîne vide et parameters: null
        let _ = save_guided_draft_step(
            &store,
            &session,
            auth_gen,
            draft_uuid,
            2,
            2,
            &json!({
                "provider_profile_ref": "prof.local",
                "budget_micros": 1000,
                "parameters": { "k": "v" }
            }),
        )?;
        let _ = save_guided_draft_step(
            &store,
            &session,
            auth_gen,
            draft_uuid,
            3,
            3,
            &json!({
                "name": null,
                "provider_profile_ref": "   ",
                "parameters": null
            }),
        )?;

        let after_empty = store.get_guided_setup_draft(draft_id)?;
        assert_eq!(after_empty.value.draft.name, "");
        assert_eq!(after_empty.value.document.provider_profile_ref, None);
        assert_eq!(after_empty.value.document.budget_limit_micros, Some(1000));
        assert_eq!(after_empty.value.document.parameters, json!({}));

        store.shutdown()?;
        Ok(())
    }
}
