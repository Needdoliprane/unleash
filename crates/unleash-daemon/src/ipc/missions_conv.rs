// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les objectifs (`Goal`), missions, agents, conversations,
//! décisions et le démarrage guidé (`guided setup`).

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::sync::OwnedSemaphorePermit;
use unleash_domain::{CompletionPolicy, MissionId, MissionState, ProjectId, Revision};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCausationKind, IpcError, QueryEnvelope,
    QueryResponse, ReceiptState, RetryClass, Sensitivity,
};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitOutcome, EventAppendSpec,
    StoreError, UnleashStore,
};
use uuid::Uuid;

use crate::auth::AuthenticatedSession;
use crate::error::{domain_error_to_ipc_error, store_error_to_ipc_error};

use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, PreparedCommand, decode_payload,
    decode_query_payload, internal_ipc_error, publish_command_events, query_projection_response,
    run_prepared_command, simple_prepared_command, split_commit_outcome,
};

pub(super) async fn try_dispatch(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    req: DispatchRequest<'_>,
) -> Option<Result<DispatchResponse, IpcError>> {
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
    let authority = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    tokio::task::spawn_blocking(move || {
        if command.command_type == "CreateAgent" {
            store.create_agent_from_task(command, authority)
        } else {
            store.assign_published_task(command, authority)
        }
    })
    .await
    .map_err(|error| {
        internal_ipc_error(&format!("Join error agent task command: {error}"), Some(id))
    })?
    .map_err(|error| store_error_to_ipc_error(&error, Some(id)))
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
        if store_ref.inspect_command_receipt(&actor_id, cid).is_ok() {
            return Ok(env_proj);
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
