// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les workflows, runs, brouillons, validations, étapes,
//! automations et simulations.

use std::sync::Arc;

use serde_json::Value;
use unleash_domain::DraftId;
use unleash_harness::contract::{
    SchemaCheck, SchemaRuleError, SchemaVerdict, evaluate_schema_rule,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, IpcError, QueryEnvelope, QueryResponse, ReasonCode,
    ReceiptState, RetryClass, canonical_sha256,
};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitOutcome, StoreError,
    UnleashStore, WorkflowEntryContract, WorkflowEntryRulePass,
};

use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use crate::workflow_validation_catalogue::{local_contract_rules, matches_local_contract_profile};

use super::{
    DaemonRuntimeState, DispatchRequest, DispatchResponse, PreparedCommand, decode_query_payload,
    finish_direct_command, internal_ipc_error, invalid_projection, query_projection_response,
    run_prepared_command, simple_prepared_command,
};

const MAX_PAGE_SIZE: u32 = 200;
const DEFAULT_PAGE_SIZE: u32 = 50;
const MAX_SIMULATION_PATHS: u32 = 1000;

pub(super) async fn try_dispatch(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    req: DispatchRequest<'_>,
) -> Option<Result<DispatchResponse, IpcError>> {
    match req {
        DispatchRequest::Query(query) => try_dispatch_query(state, session, query)
            .await
            .map(|res| res.map(DispatchResponse::Query)),
        DispatchRequest::Command { cmd, .. } => try_dispatch_command(state, session, cmd)
            .await
            .map(|res| res.map(DispatchResponse::Command)),
    }
}

async fn try_dispatch_query(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Option<Result<QueryResponse, IpcError>> {
    match query.query_type.as_str() {
        "GetRun" => Some(query_workflow_run(state, session, query).await),
        "ListRuns" => Some(query_run_list(state, session, query).await),
        "GetWorkflowDraft" => Some(query_workflow_draft(state, session, query).await),
        "GetWorkflowValidation" => Some(query_workflow_validation(state, session, query).await),
        "ListWorkflows" => Some(workflow_ops::query_list_workflows(state, session, query).await),
        "GetWorkflowVersion" => {
            Some(workflow_ops::query_workflow_version(state, session, query).await)
        }
        "GetWorkflowSimulation" => {
            Some(workflow_ops::query_workflow_simulation(state, session, query).await)
        }
        "SearchAutomations" => {
            Some(automation_ops::query_search_automations(state, session, query).await)
        }
        "GetAutomationDraft" => {
            Some(automation_ops::query_automation_draft(state, session, query).await)
        }
        "GetAutomationVersion" => {
            Some(automation_ops::query_automation_version(state, session, query).await)
        }
        "GetAutomationEvaluation" => {
            Some(automation_ops::query_automation_evaluation(state, session, query).await)
        }
        "GetAutomationDataRevision" => {
            Some(automation_ops::query_automation_data_revision(state, session, query).await)
        }
        _ => None,
    }
}

async fn try_dispatch_command(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Option<Result<CommandReceipt, IpcError>> {
    match cmd.command_type.as_str() {
        "CreateRun" | "StartRun" => Some(
            match commit_workflow_run(Arc::clone(&state.store), session, cmd.clone()).await {
                Ok((outcome, event_count)) => {
                    Ok(finish_direct_command(state, outcome, event_count, false).await)
                }
                Err(err) => Err(err),
            },
        ),
        "CreateWorkflowDraft"
            if cmd
                .payload
                .get("source")
                .and_then(|source| source.get("kind"))
                .and_then(Value::as_str)
                == Some("workflow_version") =>
        {
            Some(
                match commit_workflow_draft_from_version(
                    Arc::clone(&state.store),
                    session,
                    cmd.clone(),
                )
                .await
                {
                    Ok(outcome) => Ok(finish_direct_command(state, outcome, 0, false).await),
                    Err(err) => Err(err),
                },
            )
        }
        "CreateWorkflowDraft" | "SaveWorkflowDraft" => {
            Some(match prepare_manual_workflow_draft(session, cmd.clone()) {
                Ok(prepared) => run_prepared_command(state, session, prepared).await,
                Err(err) => Err(err),
            })
        }
        "PublishWorkflowVersion" => Some(
            match commit_workflow_publication(Arc::clone(&state.store), session, cmd.clone()).await
            {
                Ok(outcome) => Ok(finish_direct_command(state, outcome, 1, false).await),
                Err(err) => Err(err),
            },
        ),
        "ValidateWorkflowDraft" => Some(
            match crate::workflow_validation_service::commit(
                Arc::clone(&state.store),
                session.clone(),
                cmd.clone(),
            )
            .await
            {
                Ok(outcome) => Ok(finish_direct_command(state, outcome, 0, false).await),
                Err(err) => Err(err),
            },
        ),
        _ => {
            if let Some(res) = workflow_ops::try_dispatch_command(state, session, cmd).await {
                return Some(res);
            }
            automation_ops::try_dispatch_command(state, session, cmd).await
        }
    }
}

async fn query_workflow_run(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let project = query.project_id.ok_or_else(invalid_projection)?;
    let payload: unleash_protocol::GetRunPayload = decode_query_payload(query)?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.get_run_snapshot(payload.run_id, project, allowed.as_ref())
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du run interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    query_projection_response(query.request_id, projection)
}

async fn query_run_list(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    // Le contrat exige l'UUID non nul du projet : une liste n'a jamais de portée implicite.
    let project = query.project_id.ok_or_else(invalid_projection)?;
    if project.as_uuid().is_nil() {
        return Err(invalid_projection());
    }
    let payload: unleash_protocol::ListRunsPayload = decode_query_payload(query)?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.list_runs_snapshot(&payload, project, allowed.as_ref())
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture de la liste des runs interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    query_projection_response(query.request_id, projection)
}

async fn query_workflow_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    // Le brouillon est propre au projet : il n'est lu que dans le projet de l'enveloppe.
    let project = query.project_id.ok_or_else(invalid_projection)?;
    let payload: unleash_protocol::GetWorkflowDraftPayload = decode_query_payload(query)?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.get_workflow_draft_snapshot(payload.draft_id, project, allowed.as_ref())
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du brouillon interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    query_projection_response(query.request_id, projection)
}

async fn query_workflow_validation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let project = query.project_id.ok_or_else(invalid_projection)?;
    let payload: unleash_protocol::GetWorkflowValidationPayload = decode_query_payload(query)?;
    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let projection = tokio::task::spawn_blocking(move || {
        store.get_workflow_validation_snapshot(
            payload.validation_report_id,
            project,
            allowed.as_ref(),
        )
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture du rapport de validation interrompue", None))?
    .map_err(|error| store_error_to_ipc_error(&error, None))?;
    query_projection_response(query.request_id, projection)
}

async fn commit_workflow_run(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<(CommitOutcome, usize), IpcError> {
    let id = command.command_id;
    let creating = command.command_type == "CreateRun";
    if creating {
        serde_json::from_value::<unleash_protocol::CreateRunPayload>(Value::Object(
            command.payload.clone(),
        ))
        .map_err(|_| {
            IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "Payload de préparation de run invalide",
                RetryClass::Never,
            )
            .with_command_id(id)
        })?;
    }
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    tokio::task::spawn_blocking(move || {
        if creating {
            store
                .create_prepared_workflow_run(command, caller)
                .map(|outcome| (outcome, 1))
        } else {
            store.start_prepared_workflow_run_with_contract(
                command,
                caller,
                evaluate_workflow_entry_contract,
            )
        }
    })
    .await
    .map_err(|error| {
        internal_ipc_error(
            &format!("Join error workflow run command: {error}"),
            Some(id),
        )
    })?
    .map_err(|error| store_error_to_ipc_error(&error, Some(id)))
}

fn evaluate_workflow_entry_contract(
    evidence: WorkflowEntryContract<'_>,
) -> Result<Vec<WorkflowEntryRulePass>, StoreError> {
    let unavailable =
        || StoreError::EvidenceUnavailable("pinned input contract unavailable".into());
    let contract_id = evidence.contract.entry_id.as_str();
    let version = evidence.contract.version;
    let rules =
        local_contract_rules(evidence.skill, contract_id, version).ok_or_else(unavailable)?;
    if !matches_local_contract_profile(
        evidence.profile,
        contract_id,
        version,
        evidence.skill,
        rules,
    )? {
        return Err(unavailable());
    }
    let input = SchemaCheck {
        schema: evidence.skill.get("input_schema").ok_or_else(unavailable)?,
        instance: evidence.inputs,
    };
    let output = SchemaCheck {
        schema: &Value::Null,
        instance: &Value::Null,
    };
    rules
        .iter()
        .filter(|rule| rule.get("phase").and_then(Value::as_str) == Some("input"))
        .map(|rule| {
            let rule_id = rule
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(unavailable)?;
            let validator = rule
                .get("validator")
                .and_then(Value::as_str)
                .ok_or_else(unavailable)?;
            let parameters = rule.get("parameters").ok_or_else(unavailable)?;
            let verdict =
                evaluate_schema_rule(validator, parameters, input, output).map_err(|error| {
                    StoreError::ContractViolation {
                        reason: match error {
                            SchemaRuleError::UnknownValidator => Some(ReasonCode::UnknownValidator),
                            SchemaRuleError::InvalidRuleParameters => {
                                Some(ReasonCode::InvalidRuleParameters)
                            }
                            SchemaRuleError::SchemaLimitExceeded => {
                                Some(ReasonCode::SchemaLimitExceeded)
                            }
                            _ => None,
                        },
                        message: format!("input rule {rule_id}: {error}"),
                    }
                })?;
            if verdict != SchemaVerdict::Pass {
                return Err(StoreError::ContractViolation {
                    reason: None,
                    message: format!("pinned input rule {rule_id} failed"),
                });
            }
            Ok(WorkflowEntryRulePass {
                rule_id: rule_id.to_owned(),
                rule_sha256: canonical_sha256(rule)?,
                validator: validator.to_owned(),
            })
        })
        .collect()
}

async fn commit_workflow_draft_from_version(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let id = command.command_id;
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    let allowed_projects = session.allowed_projects.clone();
    tokio::task::spawn_blocking(move || {
        store.create_workflow_draft_from_version(command, caller, allowed_projects.as_ref())
    })
    .await
    .map_err(|error| {
        internal_ipc_error(
            &format!("Join error workflow draft command: {error}"),
            Some(id),
        )
    })?
    .map_err(|error| store_error_to_ipc_error(&error, Some(id)))
}

async fn commit_workflow_publication(
    store: Arc<UnleashStore>,
    session: &AuthenticatedSession,
    command: CommandEnvelope,
) -> Result<CommitOutcome, IpcError> {
    let id = command.command_id;
    let caller = CallerAuthority {
        actor_id: session.actor_id.clone(),
        role: CallerRole::HumanOperator,
    };
    let allowed_projects = session.allowed_projects.clone();
    tokio::task::spawn_blocking(move || {
        store.publish_workflow_version(command, caller, allowed_projects.as_ref())
    })
    .await
    .map_err(|error| {
        internal_ipc_error(
            &format!("Join error workflow publication: {error}"),
            Some(id),
        )
    })?
    .map_err(|error| store_error_to_ipc_error(&error, Some(id)))
}

/// Retient un brouillon manuel : le texte est engagé tel quel, sans analyse ni normalisation.
fn prepare_manual_workflow_draft(
    session: &AuthenticatedSession,
    cmd: CommandEnvelope,
) -> Result<PreparedCommand, IpcError> {
    let cid = cmd.command_id;
    let invalid = |message: String| {
        IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
            .with_command_id(cid)
    };
    let draft = DraftId::from_uuid(cmd.aggregate_id);
    let project = cmd
        .project_id
        .ok_or_else(|| invalid(format!("{} requiert project_id", cmd.command_type)))?;
    if draft.as_uuid().is_nil() {
        return Err(invalid(format!(
            "{} : aggregate_id doit être l'UUID non nul du brouillon",
            cmd.command_type
        )));
    }
    let creating = cmd.command_type == "CreateWorkflowDraft";
    let payload = Value::Object(cmd.payload.clone());
    let invalid_payload = |_| invalid(format!("Payload {} invalide", cmd.command_type));
    let text = if creating {
        let payload: unleash_protocol::CreateWorkflowDraftPayload =
            serde_json::from_value(payload).map_err(invalid_payload)?;
        let unleash_protocol::WorkflowDraftSource::Text { text } = payload.source;
        text
    } else {
        if !(1..=unleash_protocol::MAX_WIRE_REVISION).contains(&cmd.expected_revision.as_u64()) {
            return Err(invalid(
                "SaveWorkflowDraft exige une révision positive dans la plage du protocole"
                    .to_owned(),
            ));
        }
        let payload: unleash_protocol::SaveWorkflowDraftPayload =
            serde_json::from_value(payload).map_err(invalid_payload)?;
        payload.text
    };
    // REQ-COMP-010 : la borne compte les octets UTF-8 du texte décodé, pas les caractères.
    if text.len() > unleash_protocol::MAX_WORKFLOW_DRAFT_BYTES {
        return Err(invalid(
            "Texte du brouillon au-delà de 1 048 576 octets UTF-8".to_owned(),
        ));
    }
    let text_utf8 = text.into_bytes();
    let mutation = if creating {
        CommandMutation::CreateWorkflowDraft {
            draft_id: draft,
            project_id: project,
            text_utf8,
        }
    } else {
        CommandMutation::SaveWorkflowDraft {
            draft_id: draft,
            project_id: project,
            text_utf8,
        }
    };
    Ok(simple_prepared_command(
        session,
        cmd,
        AggregateKind::WorkflowDraft,
        ReceiptState::Completed,
        None,
        mutation,
        Vec::new(),
    ))
}

mod common {
    use std::sync::Arc;

    use rusqlite::{Connection, OptionalExtension, params};
    use serde_json::Value;
    use unleash_domain::{
        ActorId, AuthorityGeneration, CommandId, ModelPolicy, ProjectId, Revision, Sequence,
        Sha256Digest, StreamId,
    };
    use unleash_harness::values::Identifier;
    use unleash_protocol::dto::ScopeKind;
    use unleash_protocol::dto::workflows_auto::AutomationMode;
    use unleash_protocol::{
        CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, IpcError, ReasonCode, RetryClass,
        compute_command_digest_v2,
    };
    use unleash_store::automations::{
        AutomationMode as StoreAutomationMode, AutomationModelPolicy,
    };
    use unleash_store::objects::PublishedObjectReference;
    use unleash_store::{
        PrepareObjectRequest, PublishObjectReferenceRequest, StoreError, UnleashStore,
    };
    use uuid::Uuid;

    use super::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE};
    use crate::auth::AuthenticatedSession;
    use crate::error::store_error_to_ipc_error;
    use crate::ipc::{
        DaemonRuntimeState, internal_ipc_error, invalid_projection, publish_command_events,
    };

    pub(super) struct StoredReplayRecord {
        pub(super) receipt: CommandReceipt,
        pub(super) command_type: String,
        pub(super) authority_generation: String,
        pub(super) response_state: String,
        pub(super) event_project_id: Option<ProjectId>,
        pub(super) event_payload: Option<Value>,
    }

    pub(super) fn invalid_cmd_err(cmd_id: CommandId, message: impl Into<String>) -> IpcError {
        IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            message.into(),
            RetryClass::Never,
        )
        .with_command_id(cmd_id)
    }

    pub(super) fn reason_cmd_err(
        cmd_id: CommandId,
        reason: ReasonCode,
        message: impl Into<String>,
    ) -> IpcError {
        IpcError::from_reason(reason, message.into()).with_command_id(cmd_id)
    }

    pub(super) fn not_found_ipc(message: impl Into<String>, cmd_id: Option<CommandId>) -> IpcError {
        let err = StoreError::NotFound(message.into()).to_ipc_error();
        if let Some(cid) = cmd_id {
            err.with_command_id(cid)
        } else {
            err
        }
    }

    pub(super) fn session_allows_project(
        session: &AuthenticatedSession,
        project_id: ProjectId,
    ) -> bool {
        session
            .allowed_projects
            .as_ref()
            .is_none_or(|allowed| allowed.contains(&project_id))
    }

    pub(super) fn ensure_project_allowed(
        session: &AuthenticatedSession,
        project_id: ProjectId,
        cmd_id: Option<CommandId>,
    ) -> Result<(), IpcError> {
        if !session_allows_project(session, project_id) {
            let err = IpcError::from_reason(
                ReasonCode::AccessDenied,
                "Ressource hors du périmètre projet autorisé",
            );
            return Err(if let Some(cid) = cmd_id {
                err.with_command_id(cid)
            } else {
                err
            });
        }
        Ok(())
    }

    pub(super) fn check_query_resource_scope(
        session: &AuthenticatedSession,
        envelope_project: Option<ProjectId>,
        owner_project: Option<ProjectId>,
    ) -> Result<(), IpcError> {
        if let Some(owner) = owner_project {
            ensure_project_allowed(session, owner, None)?;
            if envelope_project.is_some_and(|req_pid| req_pid != owner) {
                return Err(not_found_ipc("Ressource absente du projet demandé", None));
            }
        } else if session.allowed_projects.is_some() && envelope_project.is_none() {
            // Ressource globale : lisible uniquement si explicitement demandée ou portée ouverte.
            return Ok(());
        } else if let Some(req_pid) = envelope_project {
            ensure_project_allowed(session, req_pid, None)?;
            return Err(not_found_ipc("Ressource absente du projet demandé", None));
        }
        Ok(())
    }

    pub(super) fn ensure_command_scope(
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        owner_project: Option<ProjectId>,
    ) -> Result<ProjectId, IpcError> {
        if let Some(req_pid) = cmd.project_id {
            if req_pid.as_uuid().is_nil() {
                return Err(invalid_cmd_err(cmd.command_id, "project_id nul interdit"));
            }
            ensure_project_allowed(session, req_pid, Some(cmd.command_id))?;
        }
        match (owner_project, cmd.project_id) {
            (Some(owner), Some(req_pid)) => {
                ensure_project_allowed(session, owner, Some(cmd.command_id))?;
                if owner != req_pid {
                    return Err(reason_cmd_err(
                        cmd.command_id,
                        ReasonCode::AccessDenied,
                        "Ressource rattachée à un autre projet que project_id",
                    ));
                }
                Ok(owner)
            }
            (Some(owner), None) => {
                ensure_project_allowed(session, owner, Some(cmd.command_id))?;
                Ok(owner)
            }
            (None, Some(req_pid)) => Ok(req_pid),
            (None, None) => Err(invalid_cmd_err(
                cmd.command_id,
                format!("{} requiert project_id", cmd.command_type),
            )),
        }
    }

    pub(super) fn check_authority(
        store: &UnleashStore,
        cmd: &CommandEnvelope,
    ) -> Result<AuthorityGeneration, IpcError> {
        let daemon = store
            .daemon_state()
            .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;
        if cmd.authority_generation != daemon.authority_generation {
            return Err(StoreError::StaleAuthorityGeneration {
                expected: daemon.authority_generation,
                actual: cmd.authority_generation,
                command_id: Some(cmd.command_id),
            }
            .to_ipc_error());
        }
        Ok(daemon.authority_generation)
    }

    pub(super) fn wire_digest_and_hex(
        cmd: &CommandEnvelope,
    ) -> Result<(Sha256Digest, String), IpcError> {
        let wire_digest = compute_command_digest_v2(cmd).map_err(|e| {
            invalid_cmd_err(
                cmd.command_id,
                format!("Canonisation du payload impossible : {e}"),
            )
        })?;
        let combined = format!("{}:{}", cmd.command_id, wire_digest.as_prefixed_str());
        let record_hex = Sha256Digest::from_bytes(combined.as_bytes()).hex();
        Ok((wire_digest, record_hex))
    }

    pub(super) fn deterministic_uuid(tag: &str, seed: &str) -> Uuid {
        let digest = Sha256Digest::from_bytes(format!("{tag}:{seed}").as_bytes());
        let raw = digest.as_raw_bytes();
        let mut bytes = [0u8; 16];
        if let Some(prefix) = raw.get(..16) {
            bytes.copy_from_slice(prefix);
        }
        Uuid::from_bytes(bytes)
    }

    pub(super) fn read_watermark_conn(
        conn: &Connection,
        stream_id: StreamId,
    ) -> Result<EventCursor, StoreError> {
        let max_seq_i64: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
                [stream_id.to_string()],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)?;
        Ok(EventCursor::new(
            stream_id,
            Sequence::new(u64::try_from(max_seq_i64).unwrap_or(0)),
        ))
    }

    pub(super) fn inspect_stored_receipt(
        store: &UnleashStore,
        actor_id: &ActorId,
        command_id: CommandId,
    ) -> Result<Option<StoredReplayRecord>, StoreError> {
        let actor_str = actor_id.as_str().to_owned();
        let cmd_str = command_id.to_string();
        store.read_snapshot(move |conn, _| {
            let row: Option<(String, String, String, String, Option<String>)> = conn
                .query_row(
                    "SELECT receipt_id, authority_generation, command_type, response_state, response_json
                     FROM command_receipts
                     WHERE actor_id = ?1 AND command_id = ?2",
                    params![actor_str, cmd_str],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((
                receipt_id_str,
                authority_generation,
                command_type,
                response_state,
                response_json,
            )) = row
            else {
                return Ok(None);
            };
            if response_state == "tombstone" {
                return Err(StoreError::IdempotencyWindowExpired {
                    command_id,
                    receipt_id: receipt_id_str.parse()?,
                });
            }
            let receipt_raw = response_json.ok_or_else(|| {
                StoreError::InvariantViolation("reçu full sans response_json".to_owned())
            })?;
            let receipt: CommandReceipt = serde_json::from_str(&receipt_raw)?;
            let event_row: Option<(Option<String>, String)> = conn
                .query_row(
                    "SELECT project_id, payload_json
                     FROM events
                     WHERE causation_receipt_id = ?1
                     ORDER BY sequence ASC
                     LIMIT 1",
                    [receipt_id_str],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (event_project_id, event_payload) = match event_row {
                Some((proj_opt, payload_str)) => {
                    let parsed_proj = proj_opt.map(|s| s.parse()).transpose()?;
                    let parsed_payload: Value = serde_json::from_str(&payload_str)?;
                    (parsed_proj, Some(parsed_payload))
                }
                None => (None, None),
            };
            Ok(Some(StoredReplayRecord {
                receipt,
                command_type,
                authority_generation,
                response_state,
                event_project_id,
                event_payload,
            }))
        })
    }

    pub(super) async fn check_replay_by_result_ref(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        expected_result_ref: &str,
        expected_authority: AuthorityGeneration,
    ) -> Result<Option<CommandReceipt>, IpcError> {
        let store = Arc::clone(&state.store);
        let actor_id = session.actor_id.clone();
        let command_id = cmd.command_id;
        let stored = tokio::task::spawn_blocking(move || {
            inspect_stored_receipt(&store, &actor_id, command_id)
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture du reçu interrompue", Some(command_id)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(command_id)))?;

        let Some(rec) = stored else {
            return Ok(None);
        };
        if rec.response_state != "full"
            || rec.authority_generation != expected_authority.to_string()
            || rec.command_type != cmd.command_type
            || rec.receipt.result_ref.as_deref() != Some(expected_result_ref)
        {
            return Err(StoreError::IdempotencyConflict { command_id }.to_ipc_error());
        }
        if let Some(proj) = rec.event_project_id {
            ensure_project_allowed(session, proj, Some(command_id))?;
        }
        if let Some(req_proj) = cmd.project_id
            && rec.event_project_id.is_some_and(|p| p != req_proj)
        {
            return Err(StoreError::IdempotencyConflict { command_id }.to_ipc_error());
        }
        publish_command_events(state, &rec.receipt, 1, false, false).await;
        Ok(Some(rec.receipt))
    }

    pub(super) async fn check_replay_scope_and_type(
        store: &Arc<UnleashStore>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        expected_authority: AuthorityGeneration,
    ) -> Result<Option<StoredReplayRecord>, IpcError> {
        let store_ref = Arc::clone(store);
        let actor_id = session.actor_id.clone();
        let command_id = cmd.command_id;
        let stored = tokio::task::spawn_blocking(move || {
            inspect_stored_receipt(&store_ref, &actor_id, command_id)
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture du reçu interrompue", Some(command_id)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(command_id)))?;

        let Some(rec) = stored else {
            return Ok(None);
        };
        if rec.authority_generation != expected_authority.to_string()
            || rec.command_type != cmd.command_type
        {
            return Err(StoreError::IdempotencyConflict { command_id }.to_ipc_error());
        }
        if let Some(proj) = rec.event_project_id {
            ensure_project_allowed(session, proj, Some(command_id))?;
        }
        Ok(Some(rec))
    }

    pub(super) fn stage_cas_bytes_blocking(
        store: &UnleashStore,
        bytes: &[u8],
        media_type: &str,
        owner_kind: &str,
        owner_id: &str,
        source_field: &str,
    ) -> Result<(Sha256Digest, PublishedObjectReference), StoreError> {
        let hash = Sha256Digest::from_bytes(bytes);
        let byte_length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let handle = store.prepare_object(PrepareObjectRequest {
            object_hash: hash,
            byte_length,
            media_type: media_type.to_owned(),
            owner_kind: owner_kind.to_owned(),
            owner_id: owner_id.to_owned(),
        })?;
        if !handle.already_live
            && handle.is_physical_writer
            && let Err(err) = store.write_prepared_object_bytes(&handle, bytes)
        {
            let _ = store.release_pin(&handle.pin_id);
            return Err(err);
        }
        match store.publish_owned_object_reference(PublishObjectReferenceRequest {
            pin_id: handle.pin_id.clone(),
            object_hash: hash,
            object_generation: handle.object_generation,
            owner_kind: owner_kind.to_owned(),
            owner_id: owner_id.to_owned(),
            source_field: source_field.to_owned(),
        }) {
            Ok(published) => Ok((hash, published)),
            Err(err) => {
                let _ = store.release_pin(&handle.pin_id);
                Err(err)
            }
        }
    }

    pub(super) fn retire_cas_refs_blocking(
        store: &UnleashStore,
        refs: Vec<PublishedObjectReference>,
    ) {
        for handle in refs {
            let _ = store.retire_owned_object_reference(handle, "command_rollback");
        }
    }

    pub(super) fn parse_page_cursor(cursor: Option<&str>) -> Result<usize, IpcError> {
        let Some(raw) = cursor else {
            return Ok(0);
        };
        let trimmed = raw.trim();
        let offset_str = trimmed.strip_prefix("off:").unwrap_or(trimmed);
        offset_str
            .parse::<usize>()
            .map_err(|_| invalid_projection())
    }

    pub(super) fn validate_page_size(page_size: Option<u32>) -> Result<usize, IpcError> {
        let size = page_size.unwrap_or(DEFAULT_PAGE_SIZE);
        if size == 0 || size > MAX_PAGE_SIZE {
            return Err(invalid_projection());
        }
        usize::try_from(size).map_err(|_| invalid_projection())
    }

    pub(super) fn check_project_exists_blocking(
        store: &UnleashStore,
        project_id: ProjectId,
    ) -> Result<(), StoreError> {
        let exists: bool = store.read_snapshot(move |conn, _| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)",
                [project_id.to_string()],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)
        })?;
        if !exists {
            return Err(StoreError::NotFound(format!(
                "Projet introuvable : {project_id}"
            )));
        }
        Ok(())
    }

    pub(super) fn parse_expected_draft_revision(
        payload_rev: Option<u64>,
        cmd_rev: Revision,
        fallback: Option<Revision>,
        cid: CommandId,
    ) -> Result<Revision, IpcError> {
        match payload_rev {
            Some(0) => Err(invalid_cmd_err(cid, "draft_revision doit être >= 1")),
            Some(rev) => {
                if cmd_rev != Revision::INITIAL && cmd_rev.as_u64() != rev {
                    return Err(invalid_cmd_err(
                        cid,
                        "draft_revision diverge d'expected_revision",
                    ));
                }
                Ok(Revision::new(rev))
            }
            None if cmd_rev != Revision::INITIAL => Ok(cmd_rev),
            None => Ok(fallback.unwrap_or(cmd_rev)),
        }
    }

    pub(super) fn automation_mode_to_store(mode: AutomationMode) -> Option<StoreAutomationMode> {
        match mode {
            AutomationMode::Replay => Some(StoreAutomationMode::Replay),
            AutomationMode::Supervised => Some(StoreAutomationMode::Supervised),
            _ => None,
        }
    }

    pub(super) fn automation_mode_from_store(mode: StoreAutomationMode) -> AutomationMode {
        match mode {
            StoreAutomationMode::Replay => AutomationMode::Replay,
            StoreAutomationMode::Supervised => AutomationMode::Supervised,
        }
    }

    pub(super) fn model_policy_to_domain(policy: AutomationModelPolicy) -> ModelPolicy {
        match policy {
            AutomationModelPolicy::Forbidden => ModelPolicy::Forbidden,
            AutomationModelPolicy::AllowedBounded => ModelPolicy::AllowedBounded,
        }
    }

    pub(super) fn domain_model_policy_to_store(policy: ModelPolicy) -> AutomationModelPolicy {
        match policy {
            ModelPolicy::Forbidden => AutomationModelPolicy::Forbidden,
            ModelPolicy::AllowedBounded => AutomationModelPolicy::AllowedBounded,
        }
    }

    pub(super) fn required_policy_for_mode(mode: StoreAutomationMode) -> ModelPolicy {
        match mode {
            StoreAutomationMode::Replay => ModelPolicy::Forbidden,
            StoreAutomationMode::Supervised => ModelPolicy::AllowedBounded,
        }
    }

    pub(super) fn parse_supported_mode_str(raw: &str) -> Result<AutomationMode, StoreError> {
        match raw {
            "replay" => Ok(AutomationMode::Replay),
            "supervised" => Ok(AutomationMode::Supervised),
            other => Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::AutomationModePolicyMismatch),
                message: format!("mode d'automatisation non publiable : '{other}'"),
            }),
        }
    }

    pub(super) fn scope_kind_to_str(kind: ScopeKind) -> Result<&'static str, IpcError> {
        match kind {
            ScopeKind::Global => Ok("global"),
            ScopeKind::User => Ok("user"),
            ScopeKind::Project => Ok("project"),
            ScopeKind::Repository => Ok("repository"),
            ScopeKind::Workspace => Ok("workspace"),
            _ => Err(invalid_projection()),
        }
    }

    pub(super) fn truncate_display(raw: &str, max_chars: usize) -> String {
        raw.chars().take(max_chars).collect()
    }

    pub(super) fn sanitize_workflow_identifier(raw: Option<&str>) -> Result<String, IpcError> {
        let Some(candidate) = raw else {
            return Ok("wf.intent.local".to_owned());
        };
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "target_workflow_id ne peut pas être vide",
                RetryClass::Never,
            ));
        }
        trimmed.parse::<Identifier>().map_or_else(
            |_| {
                Err(IpcError::new(
                    ErrorCode::InvalidArgument,
                    None,
                    "target_workflow_id invalide pour la syntaxe DSL",
                    RetryClass::Never,
                ))
            },
            |id| Ok(id.as_str().to_owned()),
        )
    }
}

mod workflow_ops {
    use std::collections::HashSet;
    use std::sync::Arc;

    use rusqlite::{Connection, OptionalExtension, params};
    use serde_json::{Map, Value, json};
    use unleash_domain::{CommandId, DraftId, ProjectId, Revision, RunId, Sha256Digest, StepId};
    use unleash_harness::ast::{
        self, ChoiceNode, Definition, ForEachNode, Guard, Node, NodeKind, RepeatNode,
    };
    use unleash_harness::values::Scalar;
    use unleash_protocol::dto::workflows_auto::{
        AcceptStepPayload, CancelRunPayload, DraftWorkflowFromIntentPayload,
        GetWorkflowSimulationQuery, GetWorkflowVersionQuery, ListWorkflowsQuery,
        ListWorkflowsResponse, NormalizeWorkflowDraftPayload, PauseRunPayload, ResumeRunPayload,
        SimulateWorkflowPayload, WorkflowListItem, WorkflowSimulationProjection,
        WorkflowSimulationStatus, WorkflowVersionProjection,
    };
    use unleash_protocol::{
        CommandEnvelope, CommandReceipt, IpcError, QueryEnvelope, QueryResponse, ReasonCode,
    };
    use unleash_store::workflow_simulations::{
        AcceptStepRequest, CancelRunRequest, DraftWorkflowFromIntentRequest,
        NormalizeWorkflowDraftRequest, PauseRunRequest, ResumeRunRequest, SimulateWorkflowRequest,
        WorkflowSimulationRecord, WorkflowSimulationStatus as StoreSimStatus,
        WorkflowSimulationTarget,
    };
    use unleash_store::{SnapshotProjection, StoreError, UnleashStore};
    use uuid::Uuid;

    use super::MAX_SIMULATION_PATHS;
    use super::common::{
        StoredReplayRecord, check_authority, check_project_exists_blocking,
        check_query_resource_scope, check_replay_by_result_ref, check_replay_scope_and_type,
        ensure_command_scope, ensure_project_allowed, invalid_cmd_err, parse_page_cursor,
        read_watermark_conn, reason_cmd_err, sanitize_workflow_identifier, truncate_display,
        validate_page_size, wire_digest_and_hex,
    };
    use crate::auth::AuthenticatedSession;
    use crate::error::store_error_to_ipc_error;
    use crate::ipc::{
        DaemonRuntimeState, decode_command_payload, decode_query_payload,
        ensure_principal_registered, internal_ipc_error, invalid_projection,
        publish_command_events, query_projection_response,
    };

    pub(super) async fn try_dispatch_command(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Option<Result<CommandReceipt, IpcError>> {
        match cmd.command_type.as_str() {
            "DraftWorkflowFromIntent" => {
                Some(cmd_draft_workflow_from_intent(state, session, cmd).await)
            }
            "NormalizeWorkflowDraft" => {
                Some(cmd_normalize_workflow_draft(state, session, cmd).await)
            }
            "SimulateWorkflow" => Some(cmd_simulate_workflow(state, session, cmd).await),
            "PauseRun" | "ResumeRun" | "CancelRun" => {
                Some(cmd_run_control(state, session, cmd).await)
            }
            "AcceptStep" => Some(cmd_accept_step(state, session, cmd).await),
            _ => None,
        }
    }

    pub(super) async fn query_list_workflows(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        query: &QueryEnvelope,
    ) -> Result<QueryResponse, IpcError> {
        let payload: ListWorkflowsQuery = decode_query_payload(query)?;
        let page_size = validate_page_size(payload.page_size)?;
        let offset = parse_page_cursor(payload.opaque_cursor.as_deref())?;
        if let Some(req_pid) = query.project_id {
            if req_pid.as_uuid().is_nil() {
                return Err(invalid_projection());
            }
            ensure_project_allowed(session, req_pid, None)?;
        }

        let store = Arc::clone(&state.store);
        let stream_id = state.stream_id;
        let allowed = session.allowed_projects.clone();
        let req_project = query.project_id;
        let visibility_filter = payload.visibility.clone();

        let (resp, cursor) = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            store.read_snapshot(|conn, _| {
                let watermark = read_watermark_conn(conn, stream_id)?;
                let all_items = if visibility_filter.as_deref() == Some("draft") {
                    list_workflow_draft_items_conn(conn, req_project, allowed.as_ref())?
                } else {
                    list_workflow_version_items_conn(
                        conn,
                        req_project,
                        visibility_filter.as_deref(),
                        allowed.as_ref(),
                    )?
                };
                let slice: Vec<WorkflowListItem> = all_items
                    .iter()
                    .skip(offset)
                    .take(page_size)
                    .cloned()
                    .collect();
                let next_cursor = if all_items.len() > offset.saturating_add(page_size) {
                    Some(format!("off:{}", offset.saturating_add(page_size)))
                } else {
                    None
                };
                Ok((
                    ListWorkflowsResponse {
                        items: slice,
                        next_cursor,
                    },
                    watermark,
                ))
            })
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture de la liste des workflows interrompue", None))?
        .map_err(|error| store_error_to_ipc_error(&error, None))?;

        query_projection_response(
            query.request_id,
            SnapshotProjection {
                value: resp,
                cursor,
            },
        )
    }

    fn list_workflow_draft_items_conn(
        conn: &Connection,
        req_project: Option<ProjectId>,
        allowed: Option<&HashSet<ProjectId>>,
    ) -> Result<Vec<WorkflowListItem>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT draft_id, project_id, text_hash, text_utf8, revision
             FROM workflow_drafts
             ORDER BY created_at_ms DESC, draft_id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Vec<u8>>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        let mut items = Vec::new();
        for row in rows {
            let (draft_id, proj_str, hash_str, bytes, rev_i64) = row?;
            let proj: ProjectId = proj_str.parse()?;
            if allowed.is_some_and(|set| !set.contains(&proj))
                || req_project.is_some_and(|req| req != proj)
            {
                continue;
            }
            let parsed_wf_id = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| {
                    v.get("workflow_id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                })
                .unwrap_or_else(|| draft_id.clone());
            items.push(WorkflowListItem {
                workflow_id: parsed_wf_id,
                workflow_version_id: draft_id,
                version: u32::try_from(rev_i64).unwrap_or(1),
                status: "draft".to_owned(),
                digest: hash_str.parse()?,
            });
        }
        Ok(items)
    }

    fn list_workflow_version_items_conn(
        conn: &Connection,
        req_project: Option<ProjectId>,
        visibility_filter: Option<&str>,
        allowed: Option<&HashSet<ProjectId>>,
    ) -> Result<Vec<WorkflowListItem>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT wv.workflow_version_id, wp.workflow_id, wp.version, wv.visibility,
                    wv.content_hash, wv.publication_project_id
             FROM workflow_versions wv
             LEFT JOIN workflow_publication_versions wp
               ON wp.workflow_version_id = wv.workflow_version_id
             WHERE (?1 IS NULL OR wv.visibility = ?1)
               AND (?1 IS NOT NULL OR wv.visibility != 'qualification_only')
             ORDER BY wv.created_at_ms DESC, wv.workflow_version_id ASC",
        )?;
        let rows = stmt.query_map([visibility_filter], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?;
        let mut items = Vec::new();
        for row in rows {
            let (wf_ver_id, wf_id_opt, ver_opt, status, hash_str, pub_proj_opt) = row?;
            let pub_proj = pub_proj_opt.map(|s| s.parse::<ProjectId>()).transpose()?;
            if let Some(owner) = pub_proj {
                if allowed.is_some_and(|set| !set.contains(&owner))
                    || req_project.is_some_and(|req| req != owner)
                {
                    continue;
                }
            } else if req_project.is_some() {
                continue;
            }
            items.push(WorkflowListItem {
                workflow_id: wf_id_opt.unwrap_or_else(|| wf_ver_id.clone()),
                workflow_version_id: wf_ver_id,
                version: ver_opt.and_then(|v| u32::try_from(v).ok()).unwrap_or(1),
                status,
                digest: hash_str.parse()?,
            });
        }
        Ok(items)
    }

    pub(super) async fn query_workflow_version(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        query: &QueryEnvelope,
    ) -> Result<QueryResponse, IpcError> {
        let payload: GetWorkflowVersionQuery = decode_query_payload(query)?;
        let by_id = payload
            .workflow_version_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let by_key = match (
            payload
                .workflow_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            payload.version,
        ) {
            (Some(wf_id), Some(ver)) if ver >= 1 => Some((wf_id.to_owned(), ver)),
            (None, None) => None,
            _ => return Err(invalid_projection()),
        };
        if by_id.is_none() && by_key.is_none() {
            return Err(invalid_projection());
        }
        let target_wvid_opt = by_id.map(ToOwned::to_owned);
        let store = Arc::clone(&state.store);
        let req_proj = query.project_id;
        let allowed = session.allowed_projects.clone();

        let resolved = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            let resolved_id = if let Some(id) = target_wvid_opt {
                id
            } else {
                let Some((wf_id, ver)) = by_key else {
                    return Err(StoreError::InvalidArgument {
                        reason: None,
                        message: "Identifiant de version requis".to_owned(),
                    });
                };
                resolve_workflow_version_id_by_key(&store, &wf_id, ver, req_proj, allowed.as_ref())?
            };
            store.get_workflow_version(&resolved_id)
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture de version workflow interrompue", None))?
        .map_err(|error| store_error_to_ipc_error(&error, None))?;

        check_query_resource_scope(
            session,
            query.project_id,
            resolved.value.publication_project_id,
        )?;

        let rec = resolved.value;
        let projection = WorkflowVersionProjection {
            workflow_version_id: rec.workflow_version_id.clone(),
            workflow_id: rec
                .workflow_id
                .unwrap_or_else(|| rec.workflow_version_id.clone()),
            version: rec.version.unwrap_or(1),
            schema_version: rec.schema_version,
            visibility: rec.visibility,
            content_hash: rec.content_hash,
            validation_report_id: rec.validation_report_id,
            publication_project_id: rec.publication_project_id,
            created_at_ms: rec.created_at_ms.as_i64(),
        };
        query_projection_response(
            query.request_id,
            SnapshotProjection {
                value: projection,
                cursor: resolved.cursor,
            },
        )
    }

    fn resolve_workflow_version_id_by_key(
        store: &UnleashStore,
        workflow_id: &str,
        version: u32,
        req_project: Option<ProjectId>,
        allowed: Option<&HashSet<ProjectId>>,
    ) -> Result<String, StoreError> {
        store.read_snapshot(|conn, _| {
            let mut stmt = conn.prepare(
                "SELECT wp.workflow_version_id, wv.publication_project_id
                 FROM workflow_publication_versions wp
                 JOIN workflow_versions wv ON wv.workflow_version_id = wp.workflow_version_id
                 WHERE wp.workflow_id = ?1 AND wp.version = ?2
                 ORDER BY wv.created_at_ms DESC",
            )?;
            let candidates: Vec<(String, Option<String>)> = stmt
                .query_map(params![workflow_id, i64::from(version)], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if candidates.is_empty() {
                return Err(StoreError::NotFound(format!(
                    "Version de workflow introuvable : {workflow_id} v{version}"
                )));
            }
            if let Some(req_p) = req_project {
                let req_str = req_p.to_string();
                if let Some((id, _)) = candidates
                    .iter()
                    .find(|(_, owner)| owner.as_deref() == Some(req_str.as_str()))
                {
                    return Ok(id.clone());
                }
            }
            for (id, owner_opt) in &candidates {
                let owner = owner_opt
                    .as_deref()
                    .map(str::parse::<ProjectId>)
                    .transpose()?;
                if owner.is_none_or(|p| allowed.is_none_or(|set| set.contains(&p))) {
                    return Ok(id.clone());
                }
            }
            Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: "Version de workflow hors du périmètre projet autorisé".to_owned(),
            })
        })
    }

    pub(super) async fn query_workflow_simulation(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        query: &QueryEnvelope,
    ) -> Result<QueryResponse, IpcError> {
        let payload: GetWorkflowSimulationQuery = decode_query_payload(query)?;
        let sim_id_opt = payload
            .simulation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if sim_id_opt.is_none() && payload.draft_id.is_none() {
            return Err(invalid_projection());
        }
        let draft_id_opt = payload.draft_id;
        let store = Arc::clone(&state.store);
        let sim_proj = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            let target_id = match sim_id_opt {
                Some(id) => id,
                None => lookup_latest_simulation_for_draft(&store, draft_id_opt)?,
            };
            let snap = store.get_workflow_simulation(&target_id)?;
            if let Some(did) = draft_id_opt
                && snap.value.draft_id.as_deref() != Some(did.to_string().as_str())
            {
                return Err(StoreError::NotFound(format!(
                    "Simulation '{target_id}' non rattachée au brouillon '{did}'"
                )));
            }
            Ok(snap)
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture de simulation interrompue", None))?
        .map_err(|error| store_error_to_ipc_error(&error, None))?;

        check_query_resource_scope(session, query.project_id, Some(sim_proj.value.project_id))?;

        let projection = simulation_record_to_projection(sim_proj.value);
        query_projection_response(
            query.request_id,
            SnapshotProjection {
                value: projection,
                cursor: sim_proj.cursor,
            },
        )
    }

    fn lookup_latest_simulation_for_draft(
        store: &UnleashStore,
        draft_id_opt: Option<DraftId>,
    ) -> Result<String, StoreError> {
        let Some(did) = draft_id_opt else {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "simulation_id ou draft_id requis".to_owned(),
            });
        };
        store.read_snapshot(move |conn, _| {
            conn.query_row(
                "SELECT simulation_id FROM workflow_simulations
                 WHERE draft_id = ?1
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT 1",
                [did.to_string()],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| {
                StoreError::NotFound(format!(
                    "Aucune simulation trouvée pour le brouillon '{did}'"
                ))
            })
        })
    }

    fn simulation_record_to_projection(
        rec: WorkflowSimulationRecord,
    ) -> WorkflowSimulationProjection {
        let assumptions = match rec.assumptions {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        let result_status = match rec.result_status {
            StoreSimStatus::Completed => WorkflowSimulationStatus::Completed,
            StoreSimStatus::BoundedPartial => WorkflowSimulationStatus::BoundedPartial,
            StoreSimStatus::Failed => WorkflowSimulationStatus::Failed,
        };
        WorkflowSimulationProjection {
            simulation_id: rec.simulation_id,
            project_id: rec.project_id,
            draft_id: rec.draft_id,
            workflow_version_id: rec.workflow_version_id,
            validation_report_id: rec.validation_report_id,
            source_digest: rec.source_digest,
            scenario_name: rec.scenario_name,
            fixture_seed: rec.fixture_seed,
            max_paths: u32::try_from(rec.max_paths).unwrap_or(u32::MAX),
            explored_paths_count: u32::try_from(rec.explored_paths_count).unwrap_or(u32::MAX),
            unexplored_branches: rec.unexplored_branches,
            assumptions,
            trace: rec.trace,
            limitations: rec.limitations,
            result_status,
            command_receipt_id: rec.command_receipt_id,
            created_by_actor: rec.created_by_actor,
            created_at_ms: rec.created_at_ms.as_i64(),
        }
    }

    async fn cmd_draft_workflow_from_intent(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: DraftWorkflowFromIntentPayload =
            decode_command_payload(cmd, "Payload DraftWorkflowFromIntent invalide")?;
        if cmd.aggregate_id.is_nil() {
            return Err(invalid_cmd_err(cid, "aggregate_id nul interdit"));
        }
        let project_id = ensure_command_scope(session, cmd, None)?;
        let intent_trimmed = payload.intent_text.trim();
        if intent_trimmed.is_empty() {
            return Err(invalid_cmd_err(cid, "intent_text ne peut pas être vide"));
        }
        let wf_id = sanitize_workflow_identifier(payload.target_workflow_id.as_deref())
            .map_err(|err| err.with_command_id(cid))?;
        let (wire_digest, _) = wire_digest_and_hex(cmd)?;
        let wire_tag = format!("wire_digest:{}", wire_digest.as_prefixed_str());

        if let Some(rec) = check_replay_scope_and_type(&state.store, session, cmd, auth).await? {
            if !intent_replay_matches(&rec, project_id, cmd.aggregate_id, &wire_tag) {
                return Err(StoreError::IdempotencyConflict { command_id: cid }.to_ipc_error());
            }
            publish_command_events(state, &rec.receipt, 1, false, false).await;
            return Ok(rec.receipt);
        }

        if cmd.expected_revision != Revision::INITIAL {
            return Err(StoreError::RevisionConflict {
                current_revision: Revision::INITIAL,
                expected_revision: cmd.expected_revision,
                command_id: Some(cid),
            }
            .to_ipc_error());
        }

        let draft_id = cmd.aggregate_id.to_string();
        ensure_intent_draft_absent(&state.store, project_id, &draft_id, cid).await?;
        let doc = build_intent_draft_doc(&wf_id, intent_trimmed);
        let initial_text_utf8 = serde_json::to_string_pretty(&doc).map_err(|_| {
            internal_ipc_error("Sérialisation brouillon intention impossible", Some(cid))
        })?;
        let (assumptions, open_questions) = build_intent_metadata(wire_tag, &payload);

        let req = DraftWorkflowFromIntentRequest {
            command_id: cid,
            request_id: cmd.request_id,
            actor_id: session.actor_id.clone(),
            authority_generation: auth,
            draft_id,
            project_id,
            intent_text: intent_trimmed.to_owned(),
            initial_text_utf8,
            assumptions,
            open_questions,
        };
        let store = Arc::clone(&state.store);
        let commit = tokio::task::spawn_blocking(move || store.draft_workflow_from_intent(req))
            .await
            .map_err(|_| internal_ipc_error("Création brouillon intention interrompue", Some(cid)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    fn intent_replay_matches(
        rec: &StoredReplayRecord,
        project_id: ProjectId,
        aggregate_id: Uuid,
        wire_tag: &str,
    ) -> bool {
        rec.event_project_id.is_some_and(|p| p == project_id)
            && rec.receipt.aggregate_id == aggregate_id
            && rec
                .event_payload
                .as_ref()
                .and_then(|v| v.get("assumptions"))
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().filter_map(Value::as_str).any(|s| s == wire_tag))
    }

    async fn ensure_intent_draft_absent(
        store: &Arc<UnleashStore>,
        project_id: ProjectId,
        draft_id: &str,
        cid: CommandId,
    ) -> Result<(), IpcError> {
        let store_check = Arc::clone(store);
        let check_draft = draft_id.to_owned();
        tokio::task::spawn_blocking(move || -> Result<(), StoreError> {
            check_project_exists_blocking(&store_check, project_id)?;
            let exists: bool = store_check.read_snapshot(move |conn, _| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM workflow_drafts WHERE draft_id = ?1)",
                    [check_draft],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)
            })?;
            if exists {
                return Err(StoreError::RevisionConflict {
                    current_revision: Revision::new(1),
                    expected_revision: Revision::INITIAL,
                    command_id: Some(cid),
                });
            }
            Ok(())
        })
        .await
        .map_err(|_| internal_ipc_error("Vérification du brouillon interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    fn build_intent_draft_doc(wf_id: &str, intent_trimmed: &str) -> Value {
        json!({
            "schema_version": "unleash.workflow.v1.1",
            "workflow_id": wf_id,
            "version": 1,
            "name": format!("Brouillon : {}", truncate_display(intent_trimmed, 80)),
            "description": intent_trimmed,
            "model_policy": "forbidden",
            "bindings": {},
            "budget": {
                "max_duration_seconds": 60,
                "max_step_activations": 1,
                "max_llm_calls": 0,
                "max_output_tokens": 0,
                "max_cost_microusd": 0,
                "max_agent_executions": 0,
                "max_concurrent_action_executions": 0
            },
            "body": {
                "id": "intent_root",
                "kind": "fail",
                "code": "INTENT_DRAFT",
                "message": "Brouillon initialisé depuis intention, en attente de finalisation"
            },
            "completion": {
                "success_when": {
                    "op": "eq",
                    "path": "/results/intent_root/status",
                    "value": "succeeded"
                }
            }
        })
    }

    fn build_intent_metadata(
        wire_tag: String,
        payload: &DraftWorkflowFromIntentPayload,
    ) -> (Vec<String>, Vec<String>) {
        let mut assumptions = vec![
            wire_tag,
            "Brouillon initialisé en profil déterministe unleash.workflow.v1.1 (model_policy=forbidden)".to_owned(),
        ];
        if let Some(ref profile) = payload.provider_profile_ref {
            assumptions.push(format!(
                "Profil suggéré noté sans exécution modèle : {profile}"
            ));
        }
        if let Some(budget) = payload.budget_micros {
            assumptions.push(format!("Plafond budgétaire déclaré : {budget} micro-USD"));
        }
        let open_questions =
            vec!["Compléter les étapes opérationnelles et revalider avant exécution.".to_owned()];
        (assumptions, open_questions)
    }

    async fn cmd_normalize_workflow_draft(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: NormalizeWorkflowDraftPayload =
            decode_command_payload(cmd, "Payload NormalizeWorkflowDraft invalide")?;
        let draft_uuid = payload.draft_id.map_or(cmd.aggregate_id, |id| id.as_uuid());
        if draft_uuid.is_nil() {
            return Err(invalid_cmd_err(cid, "draft_id nul interdit"));
        }
        if let Some(rev) = payload.draft_revision
            && (rev == 0
                || (cmd.expected_revision != Revision::INITIAL
                    && cmd.expected_revision.as_u64() != rev))
        {
            return Err(invalid_cmd_err(cid, "draft_revision incohérent ou nul"));
        }
        let expected_revision = payload
            .draft_revision
            .map_or(cmd.expected_revision, Revision::new);
        let draft_id = draft_uuid.to_string();

        if let Some(rec) = check_replay_scope_and_type(&state.store, session, cmd, auth).await? {
            if let Some(req_proj) = cmd.project_id
                && rec.event_project_id.is_some_and(|p| p != req_proj)
            {
                return Err(StoreError::IdempotencyConflict { command_id: cid }.to_ipc_error());
            }
            if rec.receipt.aggregate_id != draft_uuid {
                return Err(StoreError::IdempotencyConflict { command_id: cid }.to_ipc_error());
            }
        } else {
            let store_check = Arc::clone(&state.store);
            let draft_key = draft_id.clone();
            let owner_proj: ProjectId = tokio::task::spawn_blocking(move || {
                store_check.read_snapshot(move |conn, _| {
                    let raw: Option<String> = conn
                        .query_row(
                            "SELECT project_id FROM workflow_drafts WHERE draft_id = ?1",
                            [&draft_key],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let Some(s) = raw else {
                        return Err(StoreError::NotFound(format!(
                            "Brouillon de workflow introuvable : '{draft_key}'"
                        )));
                    };
                    Ok(s.parse()?)
                })
            })
            .await
            .map_err(|_| internal_ipc_error("Lecture brouillon workflow interrompue", Some(cid)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
            ensure_command_scope(session, cmd, Some(owner_proj))?;
        }

        let req = NormalizeWorkflowDraftRequest {
            command_id: cid,
            request_id: cmd.request_id,
            actor_id: session.actor_id.clone(),
            authority_generation: auth,
            draft_id,
            expected_revision,
        };
        let store = Arc::clone(&state.store);
        let commit = tokio::task::spawn_blocking(move || store.normalize_workflow_draft(req))
            .await
            .map_err(|_| internal_ipc_error("Normalisation brouillon interrompue", Some(cid)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    async fn cmd_simulate_workflow(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: SimulateWorkflowPayload =
            decode_command_payload(cmd, "Payload SimulateWorkflow invalide")?;
        if payload.draft_id.is_some() == payload.workflow_version_id.is_some() {
            return Err(invalid_cmd_err(
                cid,
                "SimulateWorkflow exige exactement l'un de draft_id ou workflow_version_id",
            ));
        }
        let max_paths = payload.max_paths.unwrap_or(16);
        if max_paths == 0 || max_paths > MAX_SIMULATION_PATHS {
            return Err(invalid_cmd_err(
                cid,
                format!("max_paths doit être dans 1..={MAX_SIMULATION_PATHS}"),
            ));
        }
        let scenario_name = match payload.scenario_name.as_deref() {
            Some(s) if s.trim().is_empty() => {
                return Err(invalid_cmd_err(cid, "scenario_name ne peut pas être vide"));
            }
            Some(s) => s.trim().to_owned(),
            None => "default".to_owned(),
        };
        let (_, record_hex) = wire_digest_and_hex(cmd)?;
        let simulation_id = format!("sim-{record_hex}");
        let expected_ref = format!("workflow-simulation:{simulation_id}");
        if let Some(receipt) =
            check_replay_by_result_ref(state, session, cmd, &expected_ref, auth).await?
        {
            return Ok(receipt);
        }

        let sim_req = prepare_simulation_request(
            &state.store,
            session,
            cmd,
            &payload,
            &simulation_id,
            scenario_name,
            max_paths,
        )
        .await?;
        let store = Arc::clone(&state.store);
        let commit = tokio::task::spawn_blocking(move || store.simulate_workflow(sim_req))
            .await
            .map_err(|_| internal_ipc_error("Simulation workflow interrompue", Some(cid)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    async fn prepare_simulation_request(
        store: &Arc<UnleashStore>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        payload: &SimulateWorkflowPayload,
        simulation_id: &str,
        scenario_name: String,
        max_paths: u32,
    ) -> Result<SimulateWorkflowRequest, IpcError> {
        let cid = cmd.command_id;
        let store_ref = Arc::clone(store);
        let draft_id = payload.draft_id;
        let wf_ver_id = payload.workflow_version_id.clone();
        let validation_report_id = payload.validation_report_id.clone();
        let cmd_proj = cmd.project_id;
        let allowed = session.allowed_projects.clone();

        let (owner_project, target, source_digest, definition_bytes) =
            tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
                if let Some(did) = draft_id {
                    load_draft_sim_target(
                        &store_ref,
                        did,
                        validation_report_id.as_deref(),
                        cmd_proj,
                        allowed.as_ref(),
                    )
                } else {
                    load_version_sim_target(
                        &store_ref,
                        wf_ver_id.as_deref(),
                        cmd_proj,
                        allowed.as_ref(),
                    )
                }
            })
            .await
            .map_err(|_| internal_ipc_error("Lecture cible simulation interrompue", Some(cid)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

        ensure_command_scope(session, cmd, Some(owner_project))?;

        let definition = ast::decode(&definition_bytes).map_err(|err| {
            reason_cmd_err(
                cid,
                ReasonCode::ContractRejected,
                format!("Définition workflow invalide pour simulation : {err}"),
            )
        })?;
        let seed = payload.seed.unwrap_or(0);
        let fixtures = payload.fixtures.clone().unwrap_or_default();
        let sim_result = simulate_ast_paths(&definition, &fixtures, seed, max_paths);
        let fixture_seed = i64::try_from(seed & 0x7FFF_FFFF_FFFF_FFFF).unwrap_or(0);

        Ok(SimulateWorkflowRequest {
            command_id: cid,
            request_id: cmd.request_id,
            actor_id: session.actor_id.clone(),
            authority_generation: cmd.authority_generation,
            simulation_id: simulation_id.to_owned(),
            project_id: owner_project,
            target,
            validation_report_id: payload.validation_report_id.clone(),
            source_digest,
            scenario_name,
            fixture_seed,
            max_paths: u64::from(max_paths),
            explored_paths_count: sim_result.explored_paths_count,
            unexplored_branches: sim_result.unexplored_branches,
            assumptions: sim_result.assumptions,
            trace: sim_result.trace,
            limitations: sim_result.limitations,
            result_status: sim_result.status,
            content_hash: None,
        })
    }

    fn load_draft_sim_target(
        store: &UnleashStore,
        did: DraftId,
        validation_report_id: Option<&str>,
        cmd_proj: Option<ProjectId>,
        allowed: Option<&HashSet<ProjectId>>,
    ) -> Result<(ProjectId, WorkflowSimulationTarget, Sha256Digest, Vec<u8>), StoreError> {
        let row: Option<(String, String, Vec<u8>)> = store.read_snapshot(move |conn, _| {
            conn.query_row(
                "SELECT project_id, text_hash, text_utf8 FROM workflow_drafts WHERE draft_id = ?1",
                [did.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)
        })?;
        let Some((proj_str, hash_str, bytes)) = row else {
            return Err(StoreError::NotFound(format!(
                "Brouillon de workflow introuvable : '{did}'"
            )));
        };
        let owner: ProjectId = proj_str.parse()?;
        if allowed.is_some_and(|set| !set.contains(&owner))
            || cmd_proj.is_some_and(|req| req != owner)
        {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: "Brouillon hors du périmètre projet autorisé".to_owned(),
            });
        }
        if validation_report_id.is_none() {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::EvidenceUnavailable),
                message: format!(
                    "validation_report_id obligatoire pour simuler le brouillon '{did}'"
                ),
            });
        }
        Ok((
            owner,
            WorkflowSimulationTarget::Draft {
                draft_id: did.to_string(),
            },
            hash_str.parse()?,
            bytes,
        ))
    }

    fn load_version_sim_target(
        store: &UnleashStore,
        wf_ver_id: Option<&str>,
        cmd_proj: Option<ProjectId>,
        allowed: Option<&HashSet<ProjectId>>,
    ) -> Result<(ProjectId, WorkflowSimulationTarget, Sha256Digest, Vec<u8>), StoreError> {
        let wvid = wf_ver_id.ok_or_else(|| StoreError::InvalidArgument {
            reason: None,
            message: "workflow_version_id manquant".to_owned(),
        })?;
        let wv = store.get_workflow_version(wvid)?.value;
        if let Some(owner) = wv.publication_project_id
            && (allowed.is_some_and(|set| !set.contains(&owner))
                || cmd_proj.is_some_and(|req| req != owner))
        {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: "Version workflow hors du périmètre projet autorisé".to_owned(),
            });
        }
        let effective_proj =
            wv.publication_project_id
                .or(cmd_proj)
                .ok_or_else(|| StoreError::InvalidArgument {
                    reason: None,
                    message: "SimulateWorkflow requiert project_id pour une version globale"
                        .to_owned(),
                })?;
        if allowed.is_some_and(|set| !set.contains(&effective_proj)) {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: "Projet hors périmètre autorisé".to_owned(),
            });
        }
        let bytes = store.read_verified_object_bytes(wv.content_hash)?;
        Ok((
            effective_proj,
            WorkflowSimulationTarget::PublishedVersion {
                workflow_version_id: wvid.to_owned(),
            },
            wv.content_hash,
            bytes,
        ))
    }

    struct AstSimulationOutcome {
        explored_paths_count: u64,
        unexplored_branches: Vec<String>,
        assumptions: Value,
        trace: Value,
        limitations: Vec<String>,
        status: StoreSimStatus,
    }

    struct SimExplorer<'a> {
        fixtures: &'a Map<String, Value>,
        max_paths: usize,
        paths_visited: usize,
        steps: Vec<Value>,
        unexplored_branches: Vec<String>,
    }

    impl SimExplorer<'_> {
        fn visit(&mut self, node: &Node, depth: usize) {
            if depth > 48 {
                self.unexplored_branches
                    .push(format!("{}:profondeur", node.id().as_str()));
                return;
            }
            if self.paths_visited >= self.max_paths {
                self.unexplored_branches.push(node.id().as_str().to_owned());
                return;
            }
            match node.kind() {
                NodeKind::Fail(fail) => self.push_leaf(json!({
                    "node_id": node.id().as_str(),
                    "kind": "fail",
                    "code": fail.code(),
                })),
                NodeKind::Task(task) => self.push_leaf(json!({
                    "node_id": node.id().as_str(),
                    "kind": "task",
                    "binding": task.binding().as_str(),
                    "simulated": true,
                })),
                NodeKind::Action(action) => self.push_leaf(json!({
                    "node_id": node.id().as_str(),
                    "kind": "action",
                    "operation": action.operation().id.as_str(),
                    "simulated": true,
                })),
                NodeKind::Sequence(seq) => {
                    for step in seq.steps() {
                        self.visit_child(step, depth + 1);
                    }
                }
                NodeKind::Parallel(par) => {
                    for branch in par.branches() {
                        self.visit_child(branch, depth + 1);
                    }
                }
                NodeKind::Choice(choice) => self.visit_choice(node.id().as_str(), choice, depth),
                NodeKind::Repeat(rep) => self.visit_repeat(node.id().as_str(), rep, depth),
                NodeKind::ForEach(fe) => self.visit_for_each(node.id().as_str(), fe, depth),
            }
        }

        fn push_leaf(&mut self, entry: Value) {
            self.paths_visited += 1;
            self.steps.push(entry);
        }

        fn visit_child(&mut self, child: &Node, next_depth: usize) {
            if self.paths_visited >= self.max_paths {
                self.unexplored_branches
                    .push(child.id().as_str().to_owned());
            } else {
                self.visit(child, next_depth);
            }
        }

        fn visit_choice(&mut self, node_id: &str, choice: &ChoiceNode, depth: usize) {
            for (idx, case) in choice.cases().enumerate() {
                if evaluate_guard_with_fixtures(case.when(), self.fixtures).unwrap_or(true) {
                    self.visit(case.then(), depth + 1);
                } else {
                    self.unexplored_branches
                        .push(format!("{node_id}:case_{idx}"));
                }
            }
            self.visit(choice.otherwise(), depth + 1);
        }

        fn visit_repeat(&mut self, node_id: &str, rep: &RepeatNode, depth: usize) {
            let iters = usize::try_from(rep.max_iterations().get())
                .unwrap_or(1)
                .min(4);
            for _ in 0..iters {
                if self.paths_visited >= self.max_paths {
                    self.unexplored_branches.push(node_id.to_owned());
                    break;
                }
                self.visit(rep.body(), depth + 1);
            }
        }

        fn visit_for_each(&mut self, node_id: &str, fe: &ForEachNode, depth: usize) {
            let count = resolve_pointer_value(self.fixtures, fe.items_path().as_str())
                .and_then(Value::as_array)
                .map_or(1, Vec::len)
                .min(self.max_paths);
            if count == 0 {
                self.paths_visited += 1;
                return;
            }
            for _ in 0..count {
                if self.paths_visited >= self.max_paths {
                    self.unexplored_branches.push(node_id.to_owned());
                    break;
                }
                self.visit(fe.body(), depth + 1);
            }
        }
    }

    fn simulate_ast_paths(
        definition: &Definition,
        fixtures: &Map<String, Value>,
        seed: u64,
        max_paths: u32,
    ) -> AstSimulationOutcome {
        let cap = usize::try_from(max_paths).unwrap_or(1).max(1);
        let mut explorer = SimExplorer {
            fixtures,
            max_paths: cap,
            paths_visited: 0,
            steps: Vec::new(),
            unexplored_branches: Vec::new(),
        };
        explorer.visit(definition.body(), 0);
        if explorer.paths_visited == 0 {
            explorer.paths_visited = 1;
        }
        let bounded_count = u64::try_from(explorer.paths_visited.min(cap)).unwrap_or(1);
        let status = if explorer.unexplored_branches.is_empty() {
            StoreSimStatus::Completed
        } else {
            StoreSimStatus::BoundedPartial
        };
        let completion_satisfied =
            evaluate_guard_with_fixtures(definition.success_when(), fixtures).unwrap_or(false);
        AstSimulationOutcome {
            explored_paths_count: bounded_count,
            unexplored_branches: explorer.unexplored_branches,
            assumptions: json!({
                "model_policy": "forbidden",
                "seed": seed,
                "fixture_keys": fixtures.keys().collect::<Vec<_>>(),
            }),
            trace: json!({
                "workflow_id": definition.workflow_id().as_str(),
                "schema_version": definition.schema_version(),
                "completion_satisfied": completion_satisfied,
                "steps": explorer.steps,
            }),
            limitations: vec![
                "Simulation déterministe pure sans exécution d'outil ni appel modèle.".to_owned(),
            ],
            status,
        }
    }

    fn resolve_pointer_value<'a>(
        fixtures: &'a Map<String, Value>,
        path: &str,
    ) -> Option<&'a Value> {
        let trimmed = path.strip_prefix('/')?;
        let mut iter = trimmed.split('/');
        let first = iter.next()?;
        let mut current = fixtures.get(first)?;
        for seg in iter {
            let key = seg.replace("~1", "/").replace("~0", "~");
            current = match current {
                Value::Object(map) => map.get(&key)?,
                Value::Array(arr) => {
                    let idx: usize = key.parse().ok()?;
                    arr.get(idx)?
                }
                _ => return None,
            };
        }
        Some(current)
    }

    fn matches_scalar(val: &Value, scalar: &Scalar) -> bool {
        match (val, scalar) {
            (Value::Bool(a), Scalar::Bool(b)) => a == b,
            (Value::Number(a), Scalar::Integer(b)) => a.as_i64() == Some(b.get()),
            (Value::String(a), Scalar::Text(b)) => a == b.as_str(),
            (Value::Null, Scalar::Null) => true,
            _ => false,
        }
    }

    fn evaluate_guard_with_fixtures(guard: &Guard, fixtures: &Map<String, Value>) -> Option<bool> {
        match guard {
            Guard::Exists { path } => {
                Some(resolve_pointer_value(fixtures, path.as_str()).is_some())
            }
            Guard::Eq { path, value } => {
                resolve_pointer_value(fixtures, path.as_str()).map(|v| matches_scalar(v, value))
            }
            Guard::Ne { path, value } => {
                resolve_pointer_value(fixtures, path.as_str()).map(|v| !matches_scalar(v, value))
            }
            Guard::Lt { path, value } => resolve_pointer_value(fixtures, path.as_str())
                .and_then(Value::as_i64)
                .map(|n| n < value.get()),
            Guard::Lte { path, value } => resolve_pointer_value(fixtures, path.as_str())
                .and_then(Value::as_i64)
                .map(|n| n <= value.get()),
            Guard::Gt { path, value } => resolve_pointer_value(fixtures, path.as_str())
                .and_then(Value::as_i64)
                .map(|n| n > value.get()),
            Guard::Gte { path, value } => resolve_pointer_value(fixtures, path.as_str())
                .and_then(Value::as_i64)
                .map(|n| n >= value.get()),
            Guard::In { path, values } => resolve_pointer_value(fixtures, path.as_str())
                .map(|v| values.iter().any(|s| matches_scalar(v, s))),
            Guard::All { terms } => terms.iter().try_fold(true, |acc, g| {
                evaluate_guard_with_fixtures(g, fixtures).map(|b| acc && b)
            }),
            Guard::Any { terms } => terms.iter().try_fold(false, |acc, g| {
                evaluate_guard_with_fixtures(g, fixtures).map(|b| acc || b)
            }),
            Guard::Not { term } => evaluate_guard_with_fixtures(term, fixtures).map(|b| !b),
        }
    }

    async fn cmd_run_control(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let (run_id, reason) = parse_run_control_inputs(cmd)?;

        if let Some(rec) = check_replay_scope_and_type(&state.store, session, cmd, auth).await? {
            if let Some(req_proj) = cmd.project_id
                && rec.event_project_id.is_some_and(|p| p != req_proj)
            {
                return Err(StoreError::IdempotencyConflict { command_id: cid }.to_ipc_error());
            }
        } else {
            let owner_proj = lookup_run_owner_project(&state.store, run_id, cid).await?;
            ensure_command_scope(session, cmd, Some(owner_proj))?;
        }

        let store = Arc::clone(&state.store);
        let expected_revision = cmd.expected_revision;
        let request_id = cmd.request_id;
        let actor_id = session.actor_id.clone();
        let command_type = cmd.command_type.clone();
        let commit = tokio::task::spawn_blocking(move || match command_type.as_str() {
            "PauseRun" => store.pause_run(PauseRunRequest {
                command_id: cid,
                request_id,
                actor_id,
                authority_generation: auth,
                run_id,
                expected_revision,
                activities_reconciled: true,
                reason,
            }),
            "ResumeRun" => store.resume_run(ResumeRunRequest {
                command_id: cid,
                request_id,
                actor_id,
                authority_generation: auth,
                run_id,
                expected_revision,
                reason,
            }),
            _ => store.cancel_run(CancelRunRequest {
                command_id: cid,
                request_id,
                actor_id,
                authority_generation: auth,
                run_id,
                expected_revision,
                reconcile_immediately: true,
                reason,
            }),
        })
        .await
        .map_err(|_| internal_ipc_error("Transition de run interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    fn parse_run_control_inputs(cmd: &CommandEnvelope) -> Result<(RunId, String), IpcError> {
        let cid = cmd.command_id;
        let (run_uuid_opt, reason_opt) = match cmd.command_type.as_str() {
            "PauseRun" => {
                let p: PauseRunPayload = decode_command_payload(cmd, "Payload PauseRun invalide")?;
                (p.run_id, p.reason)
            }
            "ResumeRun" => {
                let p: ResumeRunPayload =
                    decode_command_payload(cmd, "Payload ResumeRun invalide")?;
                (p.run_id, p.reason)
            }
            "CancelRun" => {
                let p: CancelRunPayload =
                    decode_command_payload(cmd, "Payload CancelRun invalide")?;
                (p.run_id, p.reason)
            }
            _ => return Err(invalid_cmd_err(cid, "Commande de contrôle run inconnue")),
        };
        if let Some(ref r) = reason_opt
            && r.trim().is_empty()
        {
            return Err(invalid_cmd_err(cid, "reason ne peut pas être vide"));
        }
        let reason = reason_opt.unwrap_or_else(|| match cmd.command_type.as_str() {
            "PauseRun" => "Pause opérateur".to_owned(),
            "ResumeRun" => "Reprise opérateur".to_owned(),
            _ => "Annulation opérateur".to_owned(),
        });
        let run_id = run_uuid_opt.unwrap_or_else(|| RunId::from_uuid(cmd.aggregate_id));
        if run_id.as_uuid().is_nil() {
            return Err(invalid_cmd_err(cid, "run_id nul interdit"));
        }
        Ok((run_id, reason))
    }

    async fn lookup_run_owner_project(
        store: &Arc<UnleashStore>,
        run_id: RunId,
        cid: CommandId,
    ) -> Result<ProjectId, IpcError> {
        let store_check = Arc::clone(store);
        let run_str = run_id.to_string();
        tokio::task::spawn_blocking(move || {
            store_check.read_snapshot(move |conn, _| {
                let raw: Option<String> = conn
                    .query_row(
                        "SELECT m.project_id
                         FROM workflow_runs r
                         JOIN missions m ON m.mission_id = r.mission_id
                         WHERE r.run_id = ?1",
                        [&run_str],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(s) = raw else {
                    return Err(StoreError::NotFound(format!("run introuvable : {run_id}")));
                };
                Ok(s.parse()?)
            })
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture du run interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    async fn cmd_accept_step(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: AcceptStepPayload =
            decode_command_payload(cmd, "Payload AcceptStep invalide")?;
        if let Some(ref r) = payload.reason
            && r.trim().is_empty()
        {
            return Err(invalid_cmd_err(cid, "reason ne peut pas être vide"));
        }
        let step_id = payload
            .step_id
            .unwrap_or_else(|| StepId::from_uuid(cmd.aggregate_id));
        if step_id.as_uuid().is_nil() {
            return Err(invalid_cmd_err(cid, "step_id nul interdit"));
        }
        let (wire_digest, record_hex) = wire_digest_and_hex(cmd)?;
        let decision_id = format!("dec-{record_hex}");
        let expected_ref = format!("domain-decision:{decision_id}");
        if let Some(receipt) =
            check_replay_by_result_ref(state, session, cmd, &expected_ref, auth).await?
        {
            return Ok(receipt);
        }

        let (owner_proj, step_run_id, db_attempt) =
            lookup_step_context_for_accept(&state.store, step_id, cid).await?;
        ensure_command_scope(session, cmd, Some(owner_proj))?;
        if payload.run_id.is_some_and(|r| r != step_run_id) {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::ContractRejected,
                "step_id n'appartient pas au run_id indiqué",
            ));
        }
        if payload
            .step_attempt
            .is_some_and(|att| i64::from(att) != db_attempt)
        {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::ContractRejected,
                "step_attempt diffère de la tentative courante de l'étape",
            ));
        }

        ensure_principal_registered(&state.store, session)
            .await
            .map_err(|e| e.with_command_id(cid))?;

        let evidence_ids: Vec<String> = payload
            .evidence_ids
            .iter()
            .map(ToString::to_string)
            .collect();
        let req = AcceptStepRequest {
            command_id: cid,
            request_id: cmd.request_id,
            actor_id: session.actor_id.clone(),
            authority_generation: auth,
            decision_id,
            step_id,
            expected_step_revision: cmd.expected_revision,
            decided_by_principal_id: session.actor_ref.clone(),
            owner_epoch: None,
            evidence_bundle_id: None,
            reason: payload
                .reason
                .unwrap_or_else(|| "Acceptation humaine de l'étape".to_owned()),
            payload: json!({
                "run_id": step_run_id.to_string(),
                "step_attempt": db_attempt,
                "evidence_ids": evidence_ids,
                "wire_digest": wire_digest.as_prefixed_str(),
            }),
            advance_to: None,
        };
        let store = Arc::clone(&state.store);
        let commit = tokio::task::spawn_blocking(move || store.accept_step(req))
            .await
            .map_err(|_| internal_ipc_error("Acceptation étape interrompue", Some(cid)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    async fn lookup_step_context_for_accept(
        store: &Arc<UnleashStore>,
        step_id: StepId,
        cid: CommandId,
    ) -> Result<(ProjectId, RunId, i64), IpcError> {
        let store_check = Arc::clone(store);
        let step_str = step_id.to_string();
        tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            store_check.read_snapshot(move |conn, _| {
                let row: Option<(String, String, i64)> = conn
                    .query_row(
                        "SELECT m.project_id, s.run_id, s.step_attempt
                         FROM step_instances s
                         JOIN workflow_runs r ON r.run_id = s.run_id
                         JOIN missions m ON m.mission_id = r.mission_id
                         WHERE s.step_id = ?1",
                        [&step_str],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let Some((proj_str, run_str, attempt)) = row else {
                    return Err(StoreError::NotFound(format!(
                        "étape introuvable : {step_id}"
                    )));
                };
                Ok((
                    proj_str.parse::<ProjectId>()?,
                    run_str.parse::<RunId>()?,
                    attempt,
                ))
            })
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture étape interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }
}

mod automation_ops {
    use std::collections::HashSet;
    use std::path::{Component, Path, PathBuf};
    use std::sync::Arc;

    use rusqlite::{OptionalExtension, params};
    use serde_json::{Value, json};
    use unleash_domain::{
        AuthorityGeneration, CommandId, ModelPolicy, ProjectId, RegistryVersionId, RequestId,
        Revision, RunId, Sha256Digest,
    };
    use unleash_harness::ast;
    use unleash_harness::compiler::{validate_local_references, validate_result_visibility};
    use unleash_harness::contract::VerdictStatus;
    use unleash_harness::engine::automation::csv::{
        CsvParseProfile, MAX_CSV_BYTES, MAX_CSV_ROWS, import_csv_revision,
    };
    use unleash_harness::engine::automation::evaluator::{
        AutomationEvaluationRequest, EvaluationSampleData, evaluate_automation_for_publication,
    };
    use unleash_harness::engine::automation::{ExecutionMode, validate_workflow_mode};
    use unleash_harness::profile::Profile;
    use unleash_harness::templates::{
        CsvSeparator, GuidedTemplateId, ValidatedResourcePath, compile_template,
        validate_template_params,
    };
    use unleash_protocol::dto::workflows_auto::{
        AutomationDataRevisionProjection, AutomationDataSource, AutomationDraftOrigin,
        AutomationDraftProjection, AutomationDraftState, AutomationEvaluationProjection,
        AutomationEvaluationState, AutomationMode, AutomationSummaryItem,
        AutomationVersionModeProjection, AutomationVersionProjection, CreateAutomationDraftPayload,
        DeprecateAutomationVersionPayload, EvaluateAutomationDraftPayload,
        EvaluationTargetCategory, GetAutomationDataRevisionQuery, GetAutomationDraftQuery,
        GetAutomationEvaluationQuery, GetAutomationVersionQuery, ImportAutomationDataPayload,
        LearnAutomationPayload, PublishAutomationVersionPayload, RepairAutomationPayload,
        RevokeAutomationVersionPayload, SaveAutomationDraftPayload, SearchAutomationsQuery,
        SearchAutomationsResponse, ValidateAutomationDataPayload, ValidateAutomationDraftPayload,
    };
    use unleash_protocol::{
        CommandEnvelope, CommandReceipt, IpcError, QueryEnvelope, QueryResponse, ReasonCode,
        canonical_sha256, canonicalize_to_vec,
    };
    use unleash_store::automations::{
        AutomationDataContent, AutomationDataRevisionCommit, AutomationDataRevisionRecord,
        AutomationDraftRecord, AutomationDraftState as StoreDraftState, AutomationEvaluationRecord,
        AutomationEvaluationState as StoreEvalState, AutomationMode as StoreAutomationMode,
        AutomationModePublicationSpec, AutomationModelPolicy, AutomationOriginKind,
        AutomationSummary, AutomationTargetCategory, AutomationValidationCommit,
        AutomationVersionRecord, CreateAutomationDraftRequest, DeprecateAutomationVersionRequest,
        EvaluateAutomationDraftRequest, ImportAutomationDataRequest, LearnAutomationRequest,
        PublishAutomationVersionRequest, RepairAutomationRequest, RevokeAutomationVersionRequest,
        SaveAutomationDraftRequest, SearchAutomationsQuery as StoreSearchAutomationsQuery,
        ValidateAutomationDataRequest, ValidateAutomationDraftRequest,
    };
    use unleash_store::objects::PublishedObjectReference;
    use unleash_store::{
        ObjectState, ProjectRecord, SnapshotProjection, StoreError, UnleashStore, WriteCriticality,
    };
    use uuid::Uuid;

    use super::MAX_PAGE_SIZE;
    use super::common::{
        StoredReplayRecord, automation_mode_from_store, automation_mode_to_store, check_authority,
        check_project_exists_blocking, check_query_resource_scope, check_replay_by_result_ref,
        check_replay_scope_and_type, deterministic_uuid, domain_model_policy_to_store,
        ensure_command_scope, ensure_project_allowed, invalid_cmd_err, model_policy_to_domain,
        parse_expected_draft_revision, parse_page_cursor, parse_supported_mode_str, reason_cmd_err,
        required_policy_for_mode, retire_cas_refs_blocking, scope_kind_to_str,
        stage_cas_bytes_blocking, validate_page_size, wire_digest_and_hex,
    };
    use crate::auth::AuthenticatedSession;
    use crate::error::store_error_to_ipc_error;
    use crate::ipc::{
        DaemonRuntimeState, decode_command_payload, decode_query_payload,
        ensure_principal_registered, internal_ipc_error, invalid_projection,
        publish_command_events, query_projection_response,
    };

    pub(super) async fn try_dispatch_command(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Option<Result<CommandReceipt, IpcError>> {
        match cmd.command_type.as_str() {
            "CreateAutomationDraft" => Some(cmd_create_automation_draft(state, session, cmd).await),
            "SaveAutomationDraft" => Some(cmd_save_automation_draft(state, session, cmd).await),
            "ValidateAutomationDraft" => {
                Some(cmd_validate_automation_draft(state, session, cmd).await)
            }
            "EvaluateAutomationDraft" => {
                Some(cmd_evaluate_automation_draft(state, session, cmd).await)
            }
            "PublishAutomationVersion" => {
                Some(cmd_publish_automation_version(state, session, cmd).await)
            }
            "DeprecateAutomationVersion" | "RevokeAutomationVersion" => {
                Some(cmd_version_lifecycle(state, session, cmd).await)
            }
            "LearnAutomation" => Some(cmd_learn_automation(state, session, cmd).await),
            "RepairAutomation" => Some(cmd_repair_automation(state, session, cmd).await),
            "ImportAutomationData" => Some(cmd_import_automation_data(state, session, cmd).await),
            "ValidateAutomationData" => {
                Some(cmd_validate_automation_data(state, session, cmd).await)
            }
            _ => None,
        }
    }

    // -----------------------------------------------------------------------
    // 5 Requêtes Automation
    // -----------------------------------------------------------------------

    pub(super) async fn query_search_automations(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        query: &QueryEnvelope,
    ) -> Result<QueryResponse, IpcError> {
        let payload: SearchAutomationsQuery = decode_query_payload(query)?;
        let page_size = validate_page_size(payload.page_size)?;
        let offset = parse_page_cursor(payload.opaque_cursor.as_deref())?;
        if let Some(req_pid) = query.project_id {
            if req_pid.as_uuid().is_nil() {
                return Err(invalid_projection());
            }
            ensure_project_allowed(session, req_pid, None)?;
        }
        let scope_kind_filter = payload.scope_kind.map(scope_kind_to_str).transpose()?;
        let mode_filter = payload
            .mode
            .map(|m| automation_mode_to_store(m).ok_or_else(invalid_projection))
            .transpose()?;
        let text_filter = payload
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let status_filter = payload.status.clone();
        let req_proj = query.project_id;
        let allowed = session.allowed_projects.clone();
        let store = Arc::clone(&state.store);

        let (resp, cursor) = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            let snap = store.search_automations(StoreSearchAutomationsQuery {
                scope_kind: scope_kind_filter.map(ToOwned::to_owned),
                scope_owner_key: req_proj.map(|p| p.to_string()),
                mode: mode_filter,
                publication_state: status_filter,
                text_query: text_filter,
                limit: Some(MAX_PAGE_SIZE),
            })?;
            let filtered =
                project_automation_summaries(snap.value, allowed.as_ref(), req_proj, mode_filter);
            let items: Vec<AutomationSummaryItem> = filtered
                .iter()
                .skip(offset)
                .take(page_size)
                .cloned()
                .collect();
            let next_cursor = if filtered.len() > offset.saturating_add(page_size) {
                Some(format!("off:{}", offset.saturating_add(page_size)))
            } else {
                None
            };
            Ok((
                SearchAutomationsResponse { items, next_cursor },
                snap.cursor,
            ))
        })
        .await
        .map_err(|_| internal_ipc_error("Recherche d'automatisations interrompue", None))?
        .map_err(|e| store_error_to_ipc_error(&e, None))?;

        query_projection_response(
            query.request_id,
            SnapshotProjection {
                value: resp,
                cursor,
            },
        )
    }

    fn project_automation_summaries(
        rows: Vec<AutomationSummary>,
        allowed: Option<&HashSet<ProjectId>>,
        req_proj: Option<ProjectId>,
        mode_filter: Option<StoreAutomationMode>,
    ) -> Vec<AutomationSummaryItem> {
        rows.into_iter()
            .filter(|summary| {
                if summary.scope_kind == "project" {
                    let Ok(owner) = summary.scope_owner_key.parse::<ProjectId>() else {
                        return false;
                    };
                    if allowed.is_some_and(|set| !set.contains(&owner))
                        || req_proj.is_some_and(|p| p != owner)
                    {
                        return false;
                    }
                } else if req_proj.is_some() {
                    return false;
                }
                true
            })
            .map(|summary| {
                let chosen_mode = mode_filter
                    .or_else(|| summary.modes.first().copied())
                    .unwrap_or(StoreAutomationMode::Replay);
                AutomationSummaryItem {
                    automation_id: summary.entry_id,
                    version: summary.version,
                    mode: automation_mode_from_store(chosen_mode),
                    model_policy: required_policy_for_mode(chosen_mode),
                    status: summary.publication_state,
                }
            })
            .collect()
    }

    pub(super) async fn query_automation_draft(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        query: &QueryEnvelope,
    ) -> Result<QueryResponse, IpcError> {
        let payload: GetAutomationDraftQuery = decode_query_payload(query)?;
        if payload.draft_id.trim().is_empty() || payload.revision == Some(0) {
            return Err(invalid_projection());
        }
        let draft_id = payload.draft_id.clone();
        let store = Arc::clone(&state.store);
        let snap = tokio::task::spawn_blocking(move || store.get_automation_draft(&draft_id))
            .await
            .map_err(|_| internal_ipc_error("Lecture brouillon automatisation interrompue", None))?
            .map_err(|e| store_error_to_ipc_error(&e, None))?;

        check_query_resource_scope(session, query.project_id, Some(snap.value.project_id))?;

        if let Some(expected_rev) = payload.revision
            && snap.value.revision.as_u64() != expected_rev
        {
            return Err(StoreError::RevisionConflict {
                current_revision: snap.value.revision,
                expected_revision: Revision::new(expected_rev),
                command_id: None,
            }
            .to_ipc_error());
        }
        let proj = draft_record_to_projection(snap.value)
            .map_err(|e| store_error_to_ipc_error(&e, None))?;
        query_projection_response(
            query.request_id,
            SnapshotProjection {
                value: proj,
                cursor: snap.cursor,
            },
        )
    }

    fn draft_record_to_projection(
        rec: AutomationDraftRecord,
    ) -> Result<AutomationDraftProjection, StoreError> {
        let origin_kind = match rec.origin_kind {
            AutomationOriginKind::Manual => AutomationDraftOrigin::Manual,
            AutomationOriginKind::Learn => AutomationDraftOrigin::Learn,
            AutomationOriginKind::Repair => AutomationDraftOrigin::Repair,
            AutomationOriginKind::Derived => AutomationDraftOrigin::Derived,
        };
        let state = match rec.state {
            StoreDraftState::Draft => AutomationDraftState::Draft,
            StoreDraftState::Validated => AutomationDraftState::Validated,
            StoreDraftState::Published => AutomationDraftState::Published,
            StoreDraftState::Archived => AutomationDraftState::Archived,
        };
        let supported_modes = rec
            .supported_modes
            .iter()
            .map(|m| parse_supported_mode_str(m))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(AutomationDraftProjection {
            draft_id: rec.draft_id,
            project_id: rec.project_id,
            entry_id: rec.entry_id,
            origin_kind,
            source_automation_version_id: rec.source_automation_version_id,
            source_run_id: rec.source_run_id,
            discovery_receipt_id: rec.discovery_receipt_id,
            design_invocation_id: rec.design_invocation_id,
            content_hash: rec.content_hash,
            supported_modes,
            validation_report_id: rec.validation_report_id,
            state,
            revision: rec.revision.as_u64(),
            created_by_principal_id: rec.created_by_principal_id,
            created_at_ms: rec.created_at_ms.as_i64(),
            updated_at_ms: rec.updated_at_ms.as_i64(),
        })
    }

    pub(super) async fn query_automation_version(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        query: &QueryEnvelope,
    ) -> Result<QueryResponse, IpcError> {
        let payload: GetAutomationVersionQuery = decode_query_payload(query)?;
        let by_id = payload
            .automation_version_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let by_key = match (
            payload
                .entry_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            payload.version,
        ) {
            (Some(entry_id), Some(ver)) if ver >= 1 => Some((entry_id.to_owned(), ver)),
            (None, None) => None,
            _ => return Err(invalid_projection()),
        };
        if by_id.is_none() && by_key.is_none() {
            return Err(invalid_projection());
        }
        let target_id_opt = by_id.map(ToOwned::to_owned);
        let req_proj = query.project_id;
        let allowed = session.allowed_projects.clone();
        let store = Arc::clone(&state.store);

        let snap = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            let av_id = if let Some(id) = target_id_opt {
                id
            } else {
                let Some((entry_id, ver)) = by_key else {
                    return Err(StoreError::InvalidArgument {
                        reason: None,
                        message: "Identifiant de version requis".to_owned(),
                    });
                };
                resolve_automation_version_id_by_key(
                    &store,
                    &entry_id,
                    ver,
                    req_proj,
                    allowed.as_ref(),
                )?
            };
            store.get_automation_version(&av_id)
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture version automatisation interrompue", None))?
        .map_err(|e| store_error_to_ipc_error(&e, None))?;

        let owner_project = owner_project_of_version(&snap.value)
            .map_err(|e| store_error_to_ipc_error(&e, None))?;
        check_query_resource_scope(session, query.project_id, owner_project)?;

        let projection = version_record_to_projection(snap.value);
        query_projection_response(
            query.request_id,
            SnapshotProjection {
                value: projection,
                cursor: snap.cursor,
            },
        )
    }

    fn resolve_automation_version_id_by_key(
        store: &UnleashStore,
        entry_id: &str,
        version: u32,
        req_project: Option<ProjectId>,
        allowed: Option<&HashSet<ProjectId>>,
    ) -> Result<String, StoreError> {
        store.read_snapshot(|conn, _| {
            let mut stmt = conn.prepare(
                "SELECT av.automation_version_id, rv.scope_kind, rv.scope_owner_key
                 FROM automation_versions av
                 JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
                 WHERE rv.entry_kind = 'automation' AND rv.entry_id = ?1 AND rv.version = ?2
                 ORDER BY rv.published_at_ms DESC",
            )?;
            let rows: Vec<(String, String, String)> = stmt
                .query_map(params![entry_id, i64::from(version)], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            if rows.is_empty() {
                return Err(StoreError::NotFound(format!(
                    "Version d'automatisation introuvable : {entry_id} v{version}"
                )));
            }
            if let Some(req_p) = req_project {
                let req_str = req_p.to_string();
                if let Some((id, _, _)) = rows
                    .iter()
                    .find(|(_, sk, owner)| sk == "project" && owner == &req_str)
                {
                    return Ok(id.clone());
                }
            }
            for (id, sk, owner) in &rows {
                if sk == "project" {
                    let pid: ProjectId = owner.parse()?;
                    if allowed.is_none_or(|set| set.contains(&pid)) {
                        return Ok(id.clone());
                    }
                } else {
                    return Ok(id.clone());
                }
            }
            Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: "Version d'automatisation hors périmètre autorisé".to_owned(),
            })
        })
    }

    fn owner_project_of_version(
        rec: &AutomationVersionRecord,
    ) -> Result<Option<ProjectId>, StoreError> {
        if rec.scope_kind == "project" {
            Ok(Some(rec.scope_owner_key.parse()?))
        } else {
            Ok(None)
        }
    }

    fn version_record_to_projection(rec: AutomationVersionRecord) -> AutomationVersionProjection {
        let reg_uuid = rec
            .registry_version_id
            .parse::<Uuid>()
            .unwrap_or_else(|_| deterministic_uuid("registry-version", &rec.registry_version_id));
        AutomationVersionProjection {
            automation_version_id: rec.automation_version_id,
            registry_version_id: RegistryVersionId::from_uuid(reg_uuid),
            parameter_schema_hash: rec.parameter_schema_hash.as_prefixed_str(),
            content_hash: rec.content_hash,
            modes: rec
                .modes
                .into_iter()
                .map(|m| AutomationVersionModeProjection {
                    automation_mode: automation_mode_from_store(m.automation_mode),
                    workflow_version_id: m.workflow_version_id,
                    model_policy: model_policy_to_domain(m.model_policy),
                    driver_manifest_hash: m.driver_manifest_hash,
                    contract_manifest_hash: m.contract_manifest_hash,
                })
                .collect(),
        }
    }

    pub(super) async fn query_automation_evaluation(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        query: &QueryEnvelope,
    ) -> Result<QueryResponse, IpcError> {
        let payload: GetAutomationEvaluationQuery = decode_query_payload(query)?;
        let eval_id_opt = payload
            .evaluation_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let draft_id_opt = payload
            .draft_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if eval_id_opt.is_none() && draft_id_opt.is_none() {
            return Err(invalid_projection());
        }
        let store = Arc::clone(&state.store);
        let (snap, draft_project) =
            tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
                let eval_id = match eval_id_opt {
                    Some(id) => id,
                    None => lookup_latest_eval_for_draft(&store, draft_id_opt.as_deref())?,
                };
                let snap = store.get_automation_evaluation(&eval_id)?;
                if let Some(ref expected_draft) = draft_id_opt
                    && snap.value.draft_id != *expected_draft
                {
                    return Err(StoreError::NotFound(format!(
                        "Évaluation '{eval_id}' non rattachée au brouillon '{expected_draft}'"
                    )));
                }
                let draft = store.get_automation_draft(&snap.value.draft_id)?.value;
                Ok((snap, draft.project_id))
            })
            .await
            .map_err(|_| internal_ipc_error("Lecture évaluation automatisation interrompue", None))?
            .map_err(|e| store_error_to_ipc_error(&e, None))?;

        check_query_resource_scope(session, query.project_id, Some(draft_project))?;

        let proj = evaluation_record_to_projection(snap.value);
        query_projection_response(
            query.request_id,
            SnapshotProjection {
                value: proj,
                cursor: snap.cursor,
            },
        )
    }

    fn lookup_latest_eval_for_draft(
        store: &UnleashStore,
        draft_id_opt: Option<&str>,
    ) -> Result<String, StoreError> {
        let Some(did) = draft_id_opt else {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "evaluation_id ou draft_id requis".to_owned(),
            });
        };
        let did_key = did.to_owned();
        store.read_snapshot(move |conn, _| {
            conn.query_row(
                "SELECT evaluation_id FROM automation_evaluations
                 WHERE draft_id = ?1
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT 1",
                [&did_key],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| {
                StoreError::NotFound(format!(
                    "Aucune évaluation trouvée pour le brouillon '{did_key}'"
                ))
            })
        })
    }

    fn evaluation_record_to_projection(
        rec: AutomationEvaluationRecord,
    ) -> AutomationEvaluationProjection {
        let target_category = match rec.target_category {
            AutomationTargetCategory::Simulation => EvaluationTargetCategory::Simulation,
            AutomationTargetCategory::Fixture => EvaluationTargetCategory::Fixture,
            AutomationTargetCategory::TestService => EvaluationTargetCategory::TestService,
            AutomationTargetCategory::Live => EvaluationTargetCategory::Live,
        };
        let state = match rec.state {
            StoreEvalState::Prepared => AutomationEvaluationState::Prepared,
            StoreEvalState::Running => AutomationEvaluationState::Running,
            StoreEvalState::Passed => AutomationEvaluationState::Passed,
            StoreEvalState::Failed => AutomationEvaluationState::Failed,
            StoreEvalState::Inconclusive => AutomationEvaluationState::Inconclusive,
            StoreEvalState::Cancelled => AutomationEvaluationState::Cancelled,
        };
        AutomationEvaluationProjection {
            evaluation_id: rec.evaluation_id,
            draft_id: rec.draft_id,
            draft_revision: rec.draft_revision.as_u64(),
            candidate_content_hash: rec.candidate_content_hash,
            qualification_workflow_version_id: rec.qualification_workflow_version_id,
            evaluation_run_id: rec.evaluation_run_id,
            data_revision_id: rec.data_revision_id,
            automation_mode: automation_mode_from_store(rec.automation_mode),
            model_policy: model_policy_to_domain(rec.model_policy),
            target_category,
            target_ref: rec.target_ref,
            evaluation_report_id: rec.evaluation_report_id,
            model_dispatch_count: rec.model_dispatch_count,
            model_denied_attempt_count: rec.model_denied_attempt_count,
            state,
            limitations: rec.limitations,
            command_receipt_id: rec.command_receipt_id,
            revision: rec.revision.as_u64(),
            created_at_ms: rec.created_at_ms.as_i64(),
            completed_at_ms: rec.completed_at_ms.map(|ts| ts.as_i64()),
        }
    }

    pub(super) async fn query_automation_data_revision(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        query: &QueryEnvelope,
    ) -> Result<QueryResponse, IpcError> {
        let payload: GetAutomationDataRevisionQuery = decode_query_payload(query)?;
        let rev_id_opt = payload
            .data_revision_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let sb_id_opt = payload
            .source_binding_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if rev_id_opt.is_none() && sb_id_opt.is_none() {
            return Err(invalid_projection());
        }
        let store = Arc::clone(&state.store);
        let (snap, owner_project) =
            tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
                let target_rev_id = match rev_id_opt {
                    Some(id) => id,
                    None => lookup_latest_data_revision_for_binding(&store, sb_id_opt.as_deref())?,
                };
                let snap = store.get_automation_data_revision(&target_rev_id)?;
                if let Some(ref sb) = sb_id_opt
                    && snap.value.source_binding_id != *sb
                {
                    return Err(StoreError::NotFound(format!(
                        "Révision '{target_rev_id}' non rattachée à source_binding '{sb}'"
                    )));
                }
                let sb_key = snap.value.source_binding_id.clone();
                let proj_str: String = store.read_snapshot(move |conn, _| {
                    conn.query_row(
                        "SELECT project_id FROM source_bindings WHERE source_binding_id = ?1",
                        [&sb_key],
                        |r| r.get(0),
                    )
                    .map_err(StoreError::from_rusqlite)
                })?;
                Ok((snap, proj_str.parse::<ProjectId>()?))
            })
            .await
            .map_err(|_| internal_ipc_error("Lecture révision données interrompue", None))?
            .map_err(|e| store_error_to_ipc_error(&e, None))?;

        check_query_resource_scope(session, query.project_id, Some(owner_project))?;

        let rec = snap.value;
        let proj = AutomationDataRevisionProjection {
            data_revision_id: rec.data_revision_id,
            source_binding_id: rec.source_binding_id,
            parent_data_revision_id: rec.parent_data_revision_id,
            correction_provenance_ref: rec.correction_provenance_ref,
            schema_hash: rec.schema_hash.as_prefixed_str(),
            parser_profile_hash: rec.parser_profile_hash.as_prefixed_str(),
            content_hash: rec.content_hash,
            row_count: rec.row_count,
            validation_receipt_id: rec.validation_receipt_id,
            validation_report_id: rec.validation_report_id,
            created_at_ms: rec.created_at_ms.as_i64(),
        };
        query_projection_response(
            query.request_id,
            SnapshotProjection {
                value: proj,
                cursor: snap.cursor,
            },
        )
    }

    fn lookup_latest_data_revision_for_binding(
        store: &UnleashStore,
        sb_id_opt: Option<&str>,
    ) -> Result<String, StoreError> {
        let Some(sb) = sb_id_opt else {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "data_revision_id ou source_binding_id requis".to_owned(),
            });
        };
        let sb_key = sb.to_owned();
        store.read_snapshot(move |conn, _| {
            conn.query_row(
                "SELECT data_revision_id FROM automation_data_revisions
                 WHERE source_binding_id = ?1
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT 1",
                [&sb_key],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or_else(|| {
                StoreError::NotFound(format!(
                    "Aucune révision trouvée pour source_binding '{sb_key}'"
                ))
            })
        })
    }

    // -----------------------------------------------------------------------
    // 11 Commandes Automation
    // -----------------------------------------------------------------------

    struct ParsedCreateDraft {
        project_id: ProjectId,
        draft_id: String,
        entry_id: String,
        origin_kind: AutomationOriginKind,
        supported_modes: Vec<String>,
        content_bytes: Vec<u8>,
        payload: CreateAutomationDraftPayload,
    }

    async fn cmd_create_automation_draft(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let parsed = parse_create_draft_inputs(session, cmd)?;
        let expected_hash = Sha256Digest::from_bytes(&parsed.content_bytes);

        if let Some(rec) = check_replay_scope_and_type(&state.store, session, cmd, auth).await? {
            return replay_create_automation_draft(
                state,
                session,
                cmd,
                parsed,
                expected_hash,
                auth,
                &rec,
            )
            .await;
        }
        if cmd.expected_revision != Revision::INITIAL {
            return Err(StoreError::RevisionConflict {
                current_revision: Revision::INITIAL,
                expected_revision: cmd.expected_revision,
                command_id: Some(cid),
            }
            .to_ipc_error());
        }
        ensure_principal_registered(&state.store, session)
            .await
            .map_err(|e| e.with_command_id(cid))?;

        let commit =
            execute_create_automation_draft(&state.store, session, cmd, parsed, auth).await?;
        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    fn parse_create_draft_inputs(
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<ParsedCreateDraft, IpcError> {
        let cid = cmd.command_id;
        let payload: CreateAutomationDraftPayload =
            decode_command_payload(cmd, "Payload CreateAutomationDraft invalide")?;
        if cmd.aggregate_id.is_nil() {
            return Err(invalid_cmd_err(cid, "aggregate_id nul interdit"));
        }
        let project_id = ensure_command_scope(session, cmd, None)?;
        let entry_id = payload.entry_id.trim().to_owned();
        if entry_id.is_empty() {
            return Err(invalid_cmd_err(cid, "entry_id ne peut pas être vide"));
        }
        let origin_kind = match payload.origin_kind.unwrap_or(AutomationDraftOrigin::Manual) {
            AutomationDraftOrigin::Manual => AutomationOriginKind::Manual,
            AutomationDraftOrigin::Learn => AutomationOriginKind::Learn,
            AutomationDraftOrigin::Repair => AutomationOriginKind::Repair,
            AutomationDraftOrigin::Derived => AutomationOriginKind::Derived,
            _ => return Err(invalid_cmd_err(cid, "origin_kind inconnu")),
        };
        let supported_modes = normalize_supported_modes(&payload.supported_modes, cid)?;
        let content_bytes = payload
            .content
            .clone()
            .unwrap_or_else(|| "{}".to_owned())
            .into_bytes();
        if content_bytes.len() > unleash_protocol::MAX_WORKFLOW_DRAFT_BYTES {
            return Err(invalid_cmd_err(
                cid,
                "Contenu du brouillon d'automatisation au-delà de 1 Mio",
            ));
        }
        Ok(ParsedCreateDraft {
            project_id,
            draft_id: cmd.aggregate_id.to_string(),
            entry_id,
            origin_kind,
            supported_modes,
            content_bytes,
            payload,
        })
    }

    async fn replay_create_automation_draft(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        parsed: ParsedCreateDraft,
        expected_hash: Sha256Digest,
        auth: AuthorityGeneration,
        rec: &StoredReplayRecord,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        if rec.event_project_id != Some(parsed.project_id)
            || rec.receipt.aggregate_id != cmd.aggregate_id
        {
            return Err(StoreError::IdempotencyConflict { command_id: cid }.to_ipc_error());
        }
        let req = CreateAutomationDraftRequest {
            command_id: cid,
            request_id: cmd.request_id,
            authority_generation: auth,
            actor_id: session.actor_id.clone(),
            draft_id: parsed.draft_id,
            project_id: parsed.project_id,
            entry_id: parsed.entry_id,
            origin_kind: parsed.origin_kind,
            source_automation_version_id: parsed.payload.source_automation_version_id,
            source_run_id: parsed.payload.source_run_id,
            discovery_receipt_id: parsed.payload.discovery_receipt_id,
            design_invocation_id: None,
            content_hash: expected_hash,
            supported_modes: parsed.supported_modes,
            created_by_principal_id: session.actor_ref.clone(),
        };
        let store = Arc::clone(&state.store);
        let commit = tokio::task::spawn_blocking(move || store.create_automation_draft(req))
            .await
            .map_err(|_| {
                internal_ipc_error("Rejeu brouillon automatisation interrompu", Some(cid))
            })?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        publish_command_events(state, &commit.receipt, 1, false, false).await;
        Ok(commit.receipt)
    }

    async fn execute_create_automation_draft(
        store: &Arc<UnleashStore>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        parsed: ParsedCreateDraft,
        auth: AuthorityGeneration,
    ) -> Result<unleash_store::automations::AutomationDraftCommit, IpcError> {
        let cid = cmd.command_id;
        let store_exec = Arc::clone(store);
        let principal_id = session.actor_ref.clone();
        let actor_id = session.actor_id.clone();
        let req_id = cmd.request_id;
        tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            check_project_exists_blocking(&store_exec, parsed.project_id)?;
            verify_optional_draft_fks(
                &store_exec,
                &parsed.draft_id,
                parsed.payload.source_automation_version_id.as_deref(),
                parsed.payload.source_run_id,
                parsed.payload.discovery_receipt_id.as_deref(),
                cid,
            )?;
            let (content_hash, staged_ref) = stage_cas_bytes_blocking(
                &store_exec,
                &parsed.content_bytes,
                "application/json",
                "automation_draft",
                &parsed.draft_id,
                "content_hash",
            )?;
            let req = CreateAutomationDraftRequest {
                command_id: cid,
                request_id: req_id,
                authority_generation: auth,
                actor_id,
                draft_id: parsed.draft_id,
                project_id: parsed.project_id,
                entry_id: parsed.entry_id,
                origin_kind: parsed.origin_kind,
                source_automation_version_id: parsed.payload.source_automation_version_id,
                source_run_id: parsed.payload.source_run_id,
                discovery_receipt_id: parsed.payload.discovery_receipt_id,
                design_invocation_id: None,
                content_hash,
                supported_modes: parsed.supported_modes,
                created_by_principal_id: principal_id,
            };
            let res = store_exec.create_automation_draft(req);
            if res.is_err() {
                retire_cas_refs_blocking(&store_exec, vec![staged_ref]);
            }
            res
        })
        .await
        .map_err(|_| {
            internal_ipc_error("Création brouillon automatisation interrompue", Some(cid))
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    fn verify_optional_draft_fks(
        store: &UnleashStore,
        draft_id: &str,
        src_av: Option<&str>,
        src_run: Option<RunId>,
        disc_id: Option<&str>,
        cmd_id: CommandId,
    ) -> Result<(), StoreError> {
        store.read_snapshot(|conn, _| {
            let draft_exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM automation_drafts WHERE draft_id = ?1)",
                [draft_id],
                |r| r.get(0),
            )?;
            if draft_exists {
                return Err(StoreError::RevisionConflict {
                    current_revision: Revision::new(1),
                    expected_revision: Revision::INITIAL,
                    command_id: Some(cmd_id),
                });
            }
            if let Some(av) = src_av {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM automation_versions WHERE automation_version_id = ?1)",
                    [av],
                    |r| r.get(0),
                )?;
                if !exists {
                    return Err(StoreError::NotFound(format!(
                        "source_automation_version_id introuvable : '{av}'"
                    )));
                }
            }
            if let Some(run) = src_run {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM workflow_runs WHERE run_id = ?1)",
                    [run.to_string()],
                    |r| r.get(0),
                )?;
                if !exists {
                    return Err(StoreError::NotFound(format!(
                        "source_run_id introuvable : {run}"
                    )));
                }
            }
            if let Some(disc) = disc_id {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM discovery_receipts WHERE discovery_receipt_id = ?1)",
                    [disc],
                    |r| r.get(0),
                )?;
                if !exists {
                    return Err(StoreError::NotFound(format!(
                        "discovery_receipt_id introuvable : '{disc}'"
                    )));
                }
            }
            Ok(())
        })
    }

    async fn cmd_save_automation_draft(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: SaveAutomationDraftPayload =
            decode_command_payload(cmd, "Payload SaveAutomationDraft invalide")?;
        if cmd.aggregate_id.is_nil() {
            return Err(invalid_cmd_err(cid, "aggregate_id nul interdit"));
        }
        if let Some(ref reason) = payload.reason
            && reason.trim().is_empty()
        {
            return Err(invalid_cmd_err(cid, "reason ne peut pas être vide"));
        }
        let draft_id = cmd.aggregate_id.to_string();

        if let Some(rec) = check_replay_scope_and_type(&state.store, session, cmd, auth).await? {
            return replay_save_automation_draft(state, session, cmd, &payload, &rec, auth).await;
        }

        let store = Arc::clone(&state.store);
        let did = draft_id.clone();
        let current = tokio::task::spawn_blocking(move || store.get_automation_draft(&did))
            .await
            .map_err(|_| {
                internal_ipc_error("Lecture brouillon automatisation interrompue", Some(cid))
            })?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
            .value;

        ensure_command_scope(session, cmd, Some(current.project_id))?;
        if current.revision != cmd.expected_revision {
            return Err(StoreError::RevisionConflict {
                current_revision: current.revision,
                expected_revision: cmd.expected_revision,
                command_id: Some(cid),
            }
            .to_ipc_error());
        }
        if matches!(
            current.state,
            StoreDraftState::Published | StoreDraftState::Archived
        ) {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::TerminalImmutable,
                format!("Le brouillon '{draft_id}' est figé"),
            ));
        }

        let supported_modes = match payload.supported_modes {
            Some(ref list) => normalize_supported_modes(list, cid)?,
            None => current.supported_modes.clone(),
        };
        let content_bytes_opt = payload.content.map(String::into_bytes);
        if content_bytes_opt
            .as_ref()
            .is_some_and(|b| b.len() > unleash_protocol::MAX_WORKFLOW_DRAFT_BYTES)
        {
            return Err(invalid_cmd_err(
                cid,
                "Contenu du brouillon d'automatisation au-delà de 1 Mio",
            ));
        }

        let store_exec = Arc::clone(&state.store);
        let commit = stage_and_save_automation_draft(
            &store_exec,
            session,
            cmd,
            draft_id,
            auth,
            current.content_hash,
            content_bytes_opt,
            supported_modes,
        )
        .await?;

        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Préparation CAS + sauvegarde atomique dans un bloc worker"
    )]
    async fn stage_and_save_automation_draft(
        store_exec: &Arc<UnleashStore>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        draft_id: String,
        auth: AuthorityGeneration,
        existing_hash: Sha256Digest,
        content_bytes_opt: Option<Vec<u8>>,
        supported_modes: Vec<String>,
    ) -> Result<unleash_store::automations::AutomationDraftCommit, IpcError> {
        let cid = cmd.command_id;
        let store = Arc::clone(store_exec);
        let actor_id = session.actor_id.clone();
        let expected_rev = cmd.expected_revision;
        let req_id = cmd.request_id;
        tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            let (content_hash, staged_ref) = if let Some(bytes) = content_bytes_opt {
                let (h, r) = stage_cas_bytes_blocking(
                    &store,
                    &bytes,
                    "application/json",
                    "automation_draft",
                    &draft_id,
                    "content_hash",
                )?;
                (h, Some(r))
            } else {
                (existing_hash, None)
            };
            let req = SaveAutomationDraftRequest {
                command_id: cid,
                request_id: req_id,
                authority_generation: auth,
                actor_id,
                draft_id,
                expected_revision: expected_rev,
                content_hash,
                supported_modes,
            };
            let res = store.save_automation_draft(req);
            if res.is_err()
                && let Some(r) = staged_ref
            {
                retire_cas_refs_blocking(&store, vec![r]);
            }
            res
        })
        .await
        .map_err(|_| {
            internal_ipc_error("Sauvegarde brouillon automatisation interrompue", Some(cid))
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    async fn replay_save_automation_draft(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        payload: &SaveAutomationDraftPayload,
        rec: &StoredReplayRecord,
        auth: AuthorityGeneration,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        if rec.receipt.aggregate_id != cmd.aggregate_id {
            return Err(StoreError::IdempotencyConflict { command_id: cid }.to_ipc_error());
        }
        if let Some(req_proj) = cmd.project_id
            && rec.event_project_id.is_some_and(|p| p != req_proj)
        {
            return Err(StoreError::IdempotencyConflict { command_id: cid }.to_ipc_error());
        }
        let draft_id = cmd.aggregate_id.to_string();
        let content_hash = match payload.content {
            Some(ref text) => Sha256Digest::from_bytes(text.as_bytes()),
            None => rec
                .event_payload
                .as_ref()
                .and_then(|v| v.get("content_hash"))
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| {
                    StoreError::IdempotencyConflict { command_id: cid }.to_ipc_error()
                })?,
        };
        let current = state
            .store
            .get_automation_draft(&draft_id)
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
            .value;
        let modes = match payload.supported_modes {
            Some(ref list) => normalize_supported_modes(list, cid)?,
            None => current.supported_modes,
        };
        let req = SaveAutomationDraftRequest {
            command_id: cid,
            request_id: cmd.request_id,
            authority_generation: auth,
            actor_id: session.actor_id.clone(),
            draft_id,
            expected_revision: cmd.expected_revision,
            content_hash,
            supported_modes: modes,
        };
        let store = Arc::clone(&state.store);
        let commit = tokio::task::spawn_blocking(move || store.save_automation_draft(req))
            .await
            .map_err(|_| internal_ipc_error("Rejeu sauvegarde brouillon interrompu", Some(cid)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        publish_command_events(state, &commit.receipt, 1, false, false).await;
        Ok(commit.receipt)
    }

    async fn cmd_validate_automation_draft(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: ValidateAutomationDraftPayload =
            decode_command_payload(cmd, "Payload ValidateAutomationDraft invalide")?;
        let draft_id = payload
            .draft_id
            .clone()
            .unwrap_or_else(|| cmd.aggregate_id.to_string());
        if draft_id.trim().is_empty() || Uuid::nil().to_string() == draft_id {
            return Err(invalid_cmd_err(cid, "draft_id nul ou vide interdit"));
        }
        let (_, record_hex) = wire_digest_and_hex(cmd)?;
        let evaluation_report_id = format!("aer-{record_hex}");
        let expected_ref = format!("evaluation-report:{evaluation_report_id}");
        if let Some(receipt) =
            check_replay_by_result_ref(state, session, cmd, &expected_ref, auth).await?
        {
            return Ok(receipt);
        }

        let expected_draft_revision = parse_expected_draft_revision(
            payload.draft_revision,
            cmd.expected_revision,
            None,
            cid,
        )?;
        let (draft, content_bytes) =
            load_automation_draft_with_bytes(&state.store, &draft_id, cid).await?;
        ensure_command_scope(session, cmd, Some(draft.project_id))?;
        if draft.revision != expected_draft_revision {
            return Err(StoreError::RevisionConflict {
                current_revision: draft.revision,
                expected_revision: expected_draft_revision,
                command_id: Some(cid),
            }
            .to_ipc_error());
        }
        if matches!(
            draft.state,
            StoreDraftState::Published | StoreDraftState::Archived
        ) {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::TerminalImmutable,
                format!("Le brouillon '{draft_id}' est figé"),
            ));
        }

        let (passed, checks_val) = evaluate_draft_deterministic_validity(&draft, &content_bytes);
        let report_content_hash = canonical_sha256(&checks_val)
            .map_err(|_| internal_ipc_error("Canonisation du rapport impossible", Some(cid)))?;
        let result = if passed { "valid" } else { "invalid" }.to_owned();
        let req = ValidateAutomationDraftRequest {
            command_id: cid,
            request_id: cmd.request_id,
            authority_generation: auth,
            actor_id: session.actor_id.clone(),
            draft_id,
            expected_draft_revision,
            evaluation_report_id,
            required_checks: checks_val,
            judge_policy: "deterministic.v1".to_owned(),
            result,
            passed,
            report_content_hash,
        };
        let store_exec = Arc::clone(&state.store);
        let commit: AutomationValidationCommit =
            tokio::task::spawn_blocking(move || store_exec.validate_automation_draft(req))
                .await
                .map_err(|_| {
                    internal_ipc_error("Validation brouillon automatisation interrompue", Some(cid))
                })?
                .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    async fn load_automation_draft_with_bytes(
        store: &Arc<UnleashStore>,
        draft_id: &str,
        cid: CommandId,
    ) -> Result<(AutomationDraftRecord, Vec<u8>), IpcError> {
        let store_ref = Arc::clone(store);
        let did = draft_id.to_owned();
        tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            let draft = store_ref.get_automation_draft(&did)?.value;
            let bytes = store_ref.read_verified_object_bytes(draft.content_hash)?;
            Ok((draft, bytes))
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture brouillon automatisation interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    fn evaluate_draft_deterministic_validity(
        draft: &AutomationDraftRecord,
        content_bytes: &[u8],
    ) -> (bool, Value) {
        let Ok(doc) = serde_json::from_slice::<Value>(content_bytes) else {
            return (
                false,
                json!([{
                    "check_id": "json_syntax",
                    "status": "fail",
                    "detail": "Contenu non JSON"
                }]),
            );
        };
        if let (Some(tid_raw), Some(params_val)) = (
            doc.get("template_id").and_then(Value::as_str),
            doc.get("parameters"),
        ) {
            return evaluate_q20_template_validity(draft, tid_raw, params_val);
        }
        if doc.get("schema_version").and_then(Value::as_str) == Some("unleash.workflow.v1.2")
            && let Ok(def) = ast::decode(content_bytes)
            && validate_local_references(&def).is_empty()
            && validate_result_visibility(&def).is_empty()
        {
            return (
                true,
                json!([{
                    "check_id": "workflow_v1_2_ast",
                    "status": "pass",
                    "workflow_id": def.workflow_id().as_str(),
                }]),
            );
        }
        (
            false,
            json!([{
                "check_id": "automation_structure",
                "status": "fail",
                "detail": "Le brouillon doit déclarer un template Q-20 valide ou un workflow unleash.workflow.v1.2 valide"
            }]),
        )
    }

    fn evaluate_q20_template_validity(
        draft: &AutomationDraftRecord,
        tid_raw: &str,
        params_val: &Value,
    ) -> (bool, Value) {
        let Ok(tid) = tid_raw.parse::<GuidedTemplateId>() else {
            return (
                false,
                json!([{ "check_id": "template_id", "status": "fail", "detail": "Template Q-20 inconnu" }]),
            );
        };
        let Ok(validated_params) = validate_template_params(tid, params_val) else {
            return (
                false,
                json!([{ "check_id": "template_parameters", "status": "fail", "detail": "Paramètres Q-20 invalides" }]),
            );
        };
        match compile_template(tid, &validated_params) {
            Ok(compiled) => {
                let modes_ok = !draft.supported_modes.is_empty()
                    && draft
                        .supported_modes
                        .iter()
                        .all(|m| m == compiled.execution_mode.as_str());
                if modes_ok {
                    (
                        true,
                        json!([{
                            "check_id": "template_compilation_v1_2",
                            "status": "pass",
                            "compiled_digest": compiled.normalized_digest.as_prefixed_str(),
                            "activation_upper_bound": compiled.activation_upper_bound,
                        }]),
                    )
                } else {
                    (
                        false,
                        json!([{
                            "check_id": "supported_modes_alignment",
                            "status": "fail",
                            "detail": "Modes supportés incompatibles avec le mode du template compilé"
                        }]),
                    )
                }
            }
            Err(err) => (
                false,
                json!([{
                    "check_id": "template_compilation_v1_2",
                    "status": "fail",
                    "detail": err.to_string()
                }]),
            ),
        }
    }

    async fn cmd_evaluate_automation_draft(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: EvaluateAutomationDraftPayload =
            decode_command_payload(cmd, "Payload EvaluateAutomationDraft invalide")?;
        let draft_id = payload
            .draft_id
            .clone()
            .unwrap_or_else(|| cmd.aggregate_id.to_string());
        if draft_id.trim().is_empty() || Uuid::nil().to_string() == draft_id {
            return Err(invalid_cmd_err(cid, "draft_id nul ou vide interdit"));
        }
        let (_, record_hex) = wire_digest_and_hex(cmd)?;
        let evaluation_id = format!("eval-{record_hex}");
        let expected_ref = format!("automation-evaluation:{evaluation_id}");
        if let Some(receipt) =
            check_replay_by_result_ref(state, session, cmd, &expected_ref, auth).await?
        {
            return Ok(receipt);
        }

        let (draft, content_bytes) =
            load_automation_draft_with_bytes(&state.store, &draft_id, cid).await?;
        ensure_command_scope(session, cmd, Some(draft.project_id))?;
        let (target_cat, target_ref) = resolve_eval_target(&payload, cid)?;
        let expected_draft_rev = parse_expected_draft_revision(
            payload.draft_revision,
            cmd.expected_revision,
            Some(draft.revision),
            cid,
        )?;
        if draft.revision != expected_draft_rev {
            return Err(StoreError::RevisionConflict {
                current_revision: draft.revision,
                expected_revision: expected_draft_rev,
                command_id: Some(cid),
            }
            .to_ipc_error());
        }
        let (store_mode, domain_policy, store_policy) =
            resolve_eval_mode_and_policy(&draft, &payload, cid)?;
        if let Some(ref dr_id) = payload.data_revision_id {
            verify_eval_data_revision_scope(&state.store, dr_id, draft.project_id, cid).await?;
        }
        let eval_outcome = run_deterministic_evaluation(
            &draft,
            expected_draft_rev.as_u64(),
            &content_bytes,
            payload.template_id.as_deref(),
            store_mode,
            domain_policy,
            cid,
        )?;
        ensure_principal_registered(&state.store, session)
            .await
            .map_err(|e| e.with_command_id(cid))?;

        stage_and_commit_evaluation(
            state,
            StageEvalParams {
                cid,
                req_id: cmd.request_id,
                auth,
                actor_id: session.actor_id.clone(),
                principal_id: session.actor_ref.clone(),
                evaluation_id,
                record_hex,
                draft,
                expected_draft_rev,
                data_rev: payload.data_revision_id,
                store_mode,
                store_policy,
                target_cat,
                target_ref,
                eval_outcome,
            },
        )
        .await
    }

    fn resolve_eval_target(
        payload: &EvaluateAutomationDraftPayload,
        cid: CommandId,
    ) -> Result<(AutomationTargetCategory, String), IpcError> {
        let target_cat = match payload.target {
            EvaluationTargetCategory::Simulation => AutomationTargetCategory::Simulation,
            EvaluationTargetCategory::Fixture => AutomationTargetCategory::Fixture,
            EvaluationTargetCategory::TestService => AutomationTargetCategory::TestService,
            EvaluationTargetCategory::Live => AutomationTargetCategory::Live,
            _ => return Err(invalid_cmd_err(cid, "Catégorie de cible inconnue")),
        };
        if matches!(
            payload.target,
            EvaluationTargetCategory::Live | EvaluationTargetCategory::TestService
        ) && payload.explicit_real_target_confirmed != Some(true)
        {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::ContractRejected,
                "Cible live ou test_service exige explicit_real_target_confirmed=true",
            ));
        }
        let target_ref = match payload.target_ref.as_deref().map(str::trim) {
            Some("") => return Err(invalid_cmd_err(cid, "target_ref ne peut pas être vide")),
            Some(s) => s.to_owned(),
            None if matches!(
                payload.target,
                EvaluationTargetCategory::Live | EvaluationTargetCategory::TestService
            ) =>
            {
                return Err(reason_cmd_err(
                    cid,
                    ReasonCode::ContractRejected,
                    "Cible réelle exige target_ref explicite",
                ));
            }
            None => match payload.target {
                EvaluationTargetCategory::Simulation => "simulation://local".to_owned(),
                _ => "fixture://local".to_owned(),
            },
        };
        Ok((target_cat, target_ref))
    }

    fn resolve_eval_mode_and_policy(
        draft: &AutomationDraftRecord,
        payload: &EvaluateAutomationDraftPayload,
        cid: CommandId,
    ) -> Result<(StoreAutomationMode, ModelPolicy, AutomationModelPolicy), IpcError> {
        let dto_mode = if let Some(m) = payload.automation_mode {
            m
        } else {
            let first_mode = draft.supported_modes.first().ok_or_else(|| {
                reason_cmd_err(
                    cid,
                    ReasonCode::AutomationModePolicyMismatch,
                    "Aucun mode supporté sur le brouillon",
                )
            })?;
            parse_supported_mode_str(first_mode)
                .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
        };
        let store_mode = automation_mode_to_store(dto_mode).ok_or_else(|| {
            reason_cmd_err(
                cid,
                ReasonCode::AutomationModePolicyMismatch,
                "Mode d'automatisation non supporté",
            )
        })?;
        let domain_policy = payload
            .model_policy
            .unwrap_or_else(|| required_policy_for_mode(store_mode));
        let store_policy = domain_model_policy_to_store(domain_policy);
        if (store_mode == StoreAutomationMode::Replay
            && store_policy != AutomationModelPolicy::Forbidden)
            || (store_mode == StoreAutomationMode::Supervised
                && store_policy != AutomationModelPolicy::AllowedBounded)
        {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::AutomationModePolicyMismatch,
                "Incompatibilité entre automation_mode et model_policy",
            ));
        }
        Ok((store_mode, domain_policy, store_policy))
    }

    async fn verify_eval_data_revision_scope(
        store: &Arc<UnleashStore>,
        data_rev_id: &str,
        draft_proj: ProjectId,
        cid: CommandId,
    ) -> Result<(), IpcError> {
        let store_dr = Arc::clone(store);
        let dr_key = data_rev_id.to_owned();
        tokio::task::spawn_blocking(move || -> Result<(), StoreError> {
            let dr = store_dr.get_automation_data_revision(&dr_key)?.value;
            let sb_proj_str: String = store_dr.read_snapshot(move |conn, _| {
                conn.query_row(
                    "SELECT project_id FROM source_bindings WHERE source_binding_id = ?1",
                    [dr.source_binding_id],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)
            })?;
            let sb_proj: ProjectId = sb_proj_str.parse()?;
            if sb_proj != draft_proj {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: "data_revision_id appartient à un autre projet".to_owned(),
                });
            }
            Ok(())
        })
        .await
        .map_err(|_| internal_ipc_error("Vérification data_revision_id interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    struct StageEvalParams {
        cid: CommandId,
        req_id: RequestId,
        auth: AuthorityGeneration,
        actor_id: unleash_domain::ActorId,
        principal_id: String,
        evaluation_id: String,
        record_hex: String,
        draft: AutomationDraftRecord,
        expected_draft_rev: Revision,
        data_rev: Option<String>,
        store_mode: StoreAutomationMode,
        store_policy: AutomationModelPolicy,
        target_cat: AutomationTargetCategory,
        target_ref: String,
        eval_outcome: EvalExecutionResult,
    }

    async fn stage_and_commit_evaluation(
        state: &Arc<DaemonRuntimeState>,
        p: StageEvalParams,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = p.cid;
        let checks_json = serde_json::to_string(&p.eval_outcome.checks_json)
            .map_err(|_| internal_ipc_error("Sérialisation rapport évaluation", Some(cid)))?;
        let qual_wf_ver_id = format!("wv-qual-{}", p.record_hex);
        let eval_mission_id = deterministic_uuid("eval-mission", &p.record_hex);
        let eval_run_id = RunId::from_uuid(deterministic_uuid("eval-run", &p.record_hex));
        let eval_report_id = format!("aer-eval-{}", p.record_hex);
        let store_exec = Arc::clone(&state.store);

        let commit = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            let (wf_obj_hash, staged_wf_ref) = stage_cas_bytes_blocking(
                &store_exec,
                &p.eval_outcome.compiled_bytes,
                "application/json",
                "workflow_version",
                &qual_wf_ver_id,
                "content_hash",
            )?;
            let setup_res = insert_eval_qualification_rows_tx(
                &store_exec,
                &EvalRowsSpec {
                    qual_wf_ver_id: &qual_wf_ver_id,
                    wf_obj_hash,
                    draft_proj: p.draft.project_id,
                    eval_mission_id,
                    principal_id: &p.principal_id,
                    eval_run_id,
                    bundle_hash: p.draft.content_hash,
                    eval_report_id: &eval_report_id,
                    evaluation_id: &p.evaluation_id,
                    checks_json: &checks_json,
                    passed: p.eval_outcome.passed,
                    report_digest: p.eval_outcome.report_digest,
                },
            );
            if let Err(err) = setup_res {
                retire_cas_refs_blocking(&store_exec, vec![staged_wf_ref]);
                return Err(err);
            }
            let eval_state = if p.eval_outcome.passed {
                StoreEvalState::Passed
            } else {
                StoreEvalState::Failed
            };
            let req = EvaluateAutomationDraftRequest {
                command_id: cid,
                request_id: p.req_id,
                authority_generation: p.auth,
                actor_id: p.actor_id,
                evaluation_id: p.evaluation_id,
                draft_id: p.draft.draft_id,
                draft_revision: p.expected_draft_rev,
                candidate_content_hash: p.draft.content_hash,
                qualification_workflow_version_id: qual_wf_ver_id,
                evaluation_run_id: eval_run_id,
                data_revision_id: p.data_rev,
                automation_mode: p.store_mode,
                model_policy: p.store_policy,
                target_category: p.target_cat,
                target_ref: p.target_ref,
                evaluation_report_id: Some(eval_report_id),
                model_dispatch_count: 0,
                model_denied_attempt_count: p.eval_outcome.denied_attempts,
                state: eval_state,
                limitations: p.eval_outcome.limitations,
                completed_at_ms: None,
            };
            let res = store_exec.evaluate_automation_draft(req);
            if res.is_err() {
                retire_cas_refs_blocking(&store_exec, vec![staged_wf_ref]);
            }
            res
        })
        .await
        .map_err(|_| internal_ipc_error("Évaluation automatisation interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    struct EvalRowsSpec<'a> {
        qual_wf_ver_id: &'a str,
        wf_obj_hash: Sha256Digest,
        draft_proj: ProjectId,
        eval_mission_id: Uuid,
        principal_id: &'a str,
        eval_run_id: RunId,
        bundle_hash: Sha256Digest,
        eval_report_id: &'a str,
        evaluation_id: &'a str,
        checks_json: &'a str,
        passed: bool,
        report_digest: Sha256Digest,
    }

    fn insert_eval_qualification_rows_tx(
        store: &UnleashStore,
        spec: &EvalRowsSpec<'_>,
    ) -> Result<(), StoreError> {
        let qual_wf_ver_id = spec.qual_wf_ver_id.to_owned();
        let wf_obj_hash = spec.wf_obj_hash.as_prefixed_str();
        let draft_proj = spec.draft_proj.to_string();
        let eval_mission_id = spec.eval_mission_id.to_string();
        let principal_id = spec.principal_id.to_owned();
        let eval_run_id = spec.eval_run_id.to_string();
        let bundle_hash = spec.bundle_hash.as_prefixed_str();
        let eval_report_id = spec.eval_report_id.to_owned();
        let evaluation_id = spec.evaluation_id.to_owned();
        let checks_json = spec.checks_json.to_owned();
        let result_str = if spec.passed { "passed" } else { "failed" }.to_owned();
        let report_digest = spec.report_digest.as_prefixed_str();

        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let t = now.as_i64();
            tx.execute(
                "INSERT OR IGNORE INTO workflow_versions
                 (workflow_version_id, registry_version_id, schema_version, visibility,
                  content_hash, created_at_ms, publication_project_id)
                 VALUES (?1, NULL, 1, 'qualification_only', ?2, ?3, ?4)",
                params![qual_wf_ver_id, wf_obj_hash, t, draft_proj],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO missions
                 (mission_id, project_id, owner_kind, owner_user_id, completion_policy, state, revision)
                 VALUES (?1, ?2, 'user', ?3, 'mechanical', 'succeeded', 1)",
                params![eval_mission_id, draft_proj, principal_id],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO workflow_runs
                 (run_id, mission_id, workflow_version_id, purpose, selection_reason,
                  effective_bundle_hash, state, revision, started_at_ms, ended_at_ms)
                 VALUES (?1, ?2, ?3, 'evaluation', 'EvaluateAutomationDraft qualification',
                         ?4, 'succeeded', 1, ?5, ?5)",
                params![
                    eval_run_id,
                    eval_mission_id,
                    qual_wf_ver_id,
                    bundle_hash,
                    t,
                ],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO evaluation_reports
                 (evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy,
                  result, content_hash, created_at_ms)
                 VALUES (?1, 'automation_evaluation', ?2, ?3, 'deterministic.q20.v1', ?4, ?5, ?6)",
                params![
                    eval_report_id,
                    evaluation_id,
                    checks_json,
                    result_str,
                    report_digest,
                    t,
                ],
            )?;
            Ok(())
        })
    }

    struct EvalExecutionResult {
        passed: bool,
        denied_attempts: u64,
        limitations: Vec<String>,
        checks_json: Value,
        report_digest: Sha256Digest,
        compiled_bytes: Vec<u8>,
    }

    fn run_deterministic_evaluation(
        draft: &AutomationDraftRecord,
        draft_revision: u64,
        content_bytes: &[u8],
        template_id_override: Option<&str>,
        store_mode: StoreAutomationMode,
        model_policy: ModelPolicy,
        cmd_id: CommandId,
    ) -> Result<EvalExecutionResult, IpcError> {
        let doc = serde_json::from_slice::<Value>(content_bytes).map_err(|_| {
            reason_cmd_err(
                cmd_id,
                ReasonCode::ContractRejected,
                "Contenu du brouillon non JSON pour évaluation",
            )
        })?;
        let template_str =
            template_id_override.or_else(|| doc.get("template_id").and_then(Value::as_str));
        let exec_mode = match store_mode {
            StoreAutomationMode::Replay => ExecutionMode::DeterministicReplay,
            StoreAutomationMode::Supervised => ExecutionMode::SupervisedBlocks,
        };
        if let Some(tid_raw) = template_str {
            return evaluate_q20_template(
                &draft.draft_id,
                draft_revision,
                &doc,
                tid_raw,
                exec_mode,
                model_policy,
                cmd_id,
            );
        }
        evaluate_v1_2_workflow(content_bytes, &doc, exec_mode, cmd_id)
    }

    fn evaluate_q20_template(
        draft_id: &str,
        draft_revision: u64,
        doc: &Value,
        tid_raw: &str,
        exec_mode: ExecutionMode,
        model_policy: ModelPolicy,
        cmd_id: CommandId,
    ) -> Result<EvalExecutionResult, IpcError> {
        let tid: GuidedTemplateId = tid_raw
            .parse()
            .map_err(|_| invalid_cmd_err(cmd_id, "Identifiant de template Q-20 inconnu"))?;
        let params_val = doc.get("parameters").cloned().unwrap_or_else(|| json!({}));
        let validated_params = validate_template_params(tid, &params_val)
            .map_err(|err| invalid_cmd_err(cmd_id, format!("Paramètres Q-20 invalides : {err}")))?;
        let compiled = compile_template(tid, &validated_params)
            .map_err(|err| reason_cmd_err(cmd_id, ReasonCode::ContractRejected, err.to_string()))?;
        let report = evaluate_automation_for_publication(&AutomationEvaluationRequest {
            draft_id: draft_id.to_owned(),
            draft_revision,
            template_id: tid,
            parameters: params_val,
            requested_mode: exec_mode,
            requested_model_policy: model_policy,
            expected_compiled_digest: None,
            sample_data: EvaluationSampleData::None,
            claim_check: None,
        })
        .map_err(|err| {
            reason_cmd_err(
                cmd_id,
                ReasonCode::AutomationModePolicyMismatch,
                err.to_string(),
            )
        })?;
        let checks_json = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
        Ok(EvalExecutionResult {
            passed: report.overall_verdict == VerdictStatus::Pass && report.publish_eligible,
            denied_attempts: report.model_denied_attempt_count,
            limitations: vec![
                report.summary.effect_warning,
                "qualification_only=true : aucun effet externe ni appel modèle émis.".to_owned(),
            ],
            checks_json,
            report_digest: report.report_digest,
            compiled_bytes: compiled.normalized_bytes,
        })
    }

    fn evaluate_v1_2_workflow(
        content_bytes: &[u8],
        doc: &Value,
        exec_mode: ExecutionMode,
        cmd_id: CommandId,
    ) -> Result<EvalExecutionResult, IpcError> {
        let def = ast::decode(content_bytes).map_err(|err| {
            reason_cmd_err(
                cmd_id,
                ReasonCode::ContractRejected,
                format!("Définition workflow v1.2 invalide : {err}"),
            )
        })?;
        if def.profile() != Profile::V1_2
            || !validate_local_references(&def).is_empty()
            || !validate_result_visibility(&def).is_empty()
        {
            return Err(reason_cmd_err(
                cmd_id,
                ReasonCode::ContractRejected,
                "Le brouillon n'est pas un workflow v1.2 valide",
            ));
        }
        validate_workflow_mode(&def, exec_mode).map_err(|err| {
            reason_cmd_err(
                cmd_id,
                ReasonCode::AutomationModePolicyMismatch,
                err.to_string(),
            )
        })?;
        let canonical = canonicalize_to_vec(doc)
            .map_err(|_| internal_ipc_error("Canonisation définition impossible", Some(cmd_id)))?;
        let checks_json = json!({
            "schema_version": "unleash.automation-evaluation.v1",
            "qualification_only": true,
            "model_dispatch_count": 0,
            "overall_verdict": "pass",
        });
        let report_digest = canonical_sha256(&checks_json)
            .map_err(|_| internal_ipc_error("Digest évaluation impossible", Some(cmd_id)))?;
        Ok(EvalExecutionResult {
            passed: true,
            denied_attempts: 0,
            limitations: vec![
                "qualification_only=true : 0 appel modèle, 0 effet externe.".to_owned(),
            ],
            checks_json,
            report_digest,
            compiled_bytes: canonical,
        })
    }

    async fn cmd_publish_automation_version(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: PublishAutomationVersionPayload =
            decode_command_payload(cmd, "Payload PublishAutomationVersion invalide")?;
        let draft_id = payload
            .draft_id
            .clone()
            .unwrap_or_else(|| cmd.aggregate_id.to_string());
        if draft_id.trim().is_empty() || Uuid::nil().to_string() == draft_id {
            return Err(invalid_cmd_err(cid, "draft_id nul ou vide interdit"));
        }
        let (_, record_hex) = wire_digest_and_hex(cmd)?;
        let av_id = format!("av-{record_hex}");
        let expected_ref = format!("automation-version:{av_id}");
        if let Some(receipt) =
            check_replay_by_result_ref(state, session, cmd, &expected_ref, auth).await?
        {
            return Ok(receipt);
        }

        let (draft, content_bytes, vr_id, expected_draft_revision) =
            load_publishable_draft(&state.store, session, cmd, &payload, &draft_id).await?;
        let expected_prev_ver = payload.expected_previous_version.unwrap_or(0);
        verify_publish_preconditions(
            &state.store,
            &draft,
            payload.evaluation_id.as_deref(),
            expected_prev_ver,
            cid,
        )
        .await?;
        ensure_principal_registered(&state.store, session)
            .await
            .map_err(|e| e.with_command_id(cid))?;

        let compiled_wf_bytes = extract_publishable_workflow_bytes(&content_bytes, cid)?;
        let commit = execute_publish_automation_version(
            &state.store,
            PublishExecParams {
                cid,
                req_id: cmd.request_id,
                auth,
                actor_id: session.actor_id.clone(),
                principal_id: session.actor_ref.clone(),
                draft,
                expected_draft_revision,
                expected_prev_ver,
                av_id,
                record_hex,
                vr_id,
                eval_id_note: payload.evaluation_id.unwrap_or_default(),
                release_notes: payload.release_notes.unwrap_or_default(),
                compiled_wf_bytes,
            },
        )
        .await?;

        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    async fn load_publishable_draft(
        store: &Arc<UnleashStore>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        payload: &PublishAutomationVersionPayload,
        draft_id: &str,
    ) -> Result<(AutomationDraftRecord, Vec<u8>, String, Revision), IpcError> {
        let cid = cmd.command_id;
        let (draft, content_bytes) = load_automation_draft_with_bytes(store, draft_id, cid).await?;
        ensure_command_scope(session, cmd, Some(draft.project_id))?;
        let expected_draft_revision = parse_expected_draft_revision(
            payload.draft_revision,
            cmd.expected_revision,
            Some(draft.revision),
            cid,
        )?;
        if draft.revision != expected_draft_revision {
            return Err(StoreError::RevisionConflict {
                current_revision: draft.revision,
                expected_revision: expected_draft_revision,
                command_id: Some(cid),
            }
            .to_ipc_error());
        }
        if draft.state != StoreDraftState::Validated {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::ContractRejected,
                format!(
                    "Le brouillon '{draft_id}' doit être 'validated' avant publication (état: '{}')",
                    draft.state.as_str()
                ),
            ));
        }
        let Some(vr_id) = draft.validation_report_id.clone() else {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::EvidenceUnavailable,
                "validation_report_id manquant sur le brouillon",
            ));
        };
        if payload
            .validation_report_id
            .as_deref()
            .is_some_and(|given| given != vr_id)
        {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::EvidenceSnapshotMismatch,
                "validation_report_id diverge de celui attaché au brouillon",
            ));
        }
        Ok((draft, content_bytes, vr_id, expected_draft_revision))
    }

    async fn verify_publish_preconditions(
        store: &Arc<UnleashStore>,
        draft: &AutomationDraftRecord,
        eval_id_opt: Option<&str>,
        expected_prev_ver: u32,
        cmd_id: CommandId,
    ) -> Result<(), IpcError> {
        if draft.supported_modes.is_empty() {
            return Err(reason_cmd_err(
                cmd_id,
                ReasonCode::AutomationModePolicyMismatch,
                "Aucun mode publiable déclaré sur le brouillon",
            ));
        }
        let store_ref = Arc::clone(store);
        let did = draft.draft_id.clone();
        let chash = draft.content_hash;
        let modes = draft.supported_modes.clone();
        let entry_id = draft.entry_id.clone();
        let scope_owner = draft.project_id.to_string();
        let eval_id_owned = eval_id_opt.map(ToOwned::to_owned);

        tokio::task::spawn_blocking(move || -> Result<(), StoreError> {
            if let Some(ref eid) = eval_id_owned {
                let ev = store_ref.get_automation_evaluation(eid)?.value;
                if ev.draft_id != did || ev.candidate_content_hash != chash {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::EvidenceSnapshotMismatch),
                        message: "L'évaluation indiquée ne correspond pas au brouillon courant"
                            .to_owned(),
                    });
                }
                if ev.state != StoreEvalState::Passed {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::EvidenceUnavailable),
                        message: "L'évaluation indiquée n'est pas dans l'état 'passed'".to_owned(),
                    });
                }
            }
            verify_mode_evals_and_prev_version_conn(
                &store_ref,
                &did,
                chash,
                &modes,
                &scope_owner,
                &entry_id,
                expected_prev_ver,
                cmd_id,
            )
        })
        .await
        .map_err(|_| {
            internal_ipc_error(
                "Vérification préconditions publication interrompue",
                Some(cmd_id),
            )
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd_id)))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Lecture groupée des évaluations réussies et version précédente dans un unique snapshot SQLite"
    )]
    fn verify_mode_evals_and_prev_version_conn(
        store: &UnleashStore,
        did: &str,
        chash: Sha256Digest,
        modes: &[String],
        scope_owner: &str,
        entry_id: &str,
        expected_prev_ver: u32,
        cmd_id: CommandId,
    ) -> Result<(), StoreError> {
        store.read_snapshot(move |conn, _| {
            for mode in modes {
                let has_passed: bool = conn.query_row(
                    "SELECT EXISTS(
                         SELECT 1 FROM automation_evaluations
                         WHERE draft_id = ?1
                           AND candidate_content_hash = ?2
                           AND automation_mode = ?3
                           AND state = 'passed'
                           AND (?3 != 'replay' OR model_dispatch_count = 0)
                     )",
                    params![did, chash.as_prefixed_str(), mode],
                    |r| r.get(0),
                )?;
                if !has_passed {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::EvidenceUnavailable),
                        message: format!(
                            "Aucune évaluation réussie pour le mode '{mode}' du brouillon '{did}'"
                        ),
                    });
                }
            }
            let max_ver: i64 = conn.query_row(
                "SELECT COALESCE(MAX(version), 0) FROM registry_versions
                 WHERE entry_kind = 'automation' AND scope_kind = 'project'
                   AND scope_owner_key = ?1 AND entry_id = ?2",
                params![scope_owner, entry_id],
                |r| r.get(0),
            )?;
            if max_ver != i64::from(expected_prev_ver) {
                return Err(StoreError::RevisionConflict {
                    current_revision: Revision::new(u64::try_from(max_ver).unwrap_or(0)),
                    expected_revision: Revision::new(u64::from(expected_prev_ver)),
                    command_id: Some(cmd_id),
                });
            }
            Ok(())
        })
    }

    fn extract_publishable_workflow_bytes(
        content_bytes: &[u8],
        cmd_id: CommandId,
    ) -> Result<Vec<u8>, IpcError> {
        let doc = serde_json::from_slice::<Value>(content_bytes).map_err(|_| {
            reason_cmd_err(
                cmd_id,
                ReasonCode::ContractRejected,
                "Contenu du brouillon non JSON",
            )
        })?;
        if let (Some(tid_raw), Some(params_val)) = (
            doc.get("template_id").and_then(Value::as_str),
            doc.get("parameters"),
        ) {
            let tid: GuidedTemplateId = tid_raw
                .parse()
                .map_err(|_| invalid_cmd_err(cmd_id, "Identifiant de template Q-20 inconnu"))?;
            let params = validate_template_params(tid, params_val).map_err(|err| {
                invalid_cmd_err(cmd_id, format!("Paramètres template invalides : {err}"))
            })?;
            let compiled = compile_template(tid, &params).map_err(|err| {
                reason_cmd_err(cmd_id, ReasonCode::ContractRejected, err.to_string())
            })?;
            return Ok(compiled.normalized_bytes);
        }
        canonicalize_to_vec(&doc).map_err(|_| {
            internal_ipc_error(
                "Canonisation du workflow automatisé impossible",
                Some(cmd_id),
            )
        })
    }

    struct PublishExecParams {
        cid: CommandId,
        req_id: RequestId,
        auth: AuthorityGeneration,
        actor_id: unleash_domain::ActorId,
        principal_id: String,
        draft: AutomationDraftRecord,
        expected_draft_revision: Revision,
        expected_prev_ver: u32,
        av_id: String,
        record_hex: String,
        vr_id: String,
        eval_id_note: String,
        release_notes: String,
        compiled_wf_bytes: Vec<u8>,
    }

    async fn execute_publish_automation_version(
        store: &Arc<UnleashStore>,
        p: PublishExecParams,
    ) -> Result<unleash_store::automations::AutomationVersionCommit, IpcError> {
        let cid = p.cid;
        let reg_ver_id = deterministic_uuid("registry-version", &p.record_hex).to_string();
        let disc_receipt_id = p
            .draft
            .discovery_receipt_id
            .clone()
            .unwrap_or_else(|| format!("disc-auto-{}", p.record_hex));
        let param_schema_bytes = canonicalize_to_vec(&json!({
            "schema_version": 1,
            "entry_id": p.draft.entry_id,
            "draft_id": p.draft.draft_id,
        }))
        .map_err(|_| internal_ipc_error("Canonisation schéma paramètres impossible", Some(cid)))?;

        let store_exec = Arc::clone(store);
        tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            let mut staged_refs = Vec::new();
            let (param_hash, p_ref) = stage_cas_bytes_blocking(
                &store_exec,
                &param_schema_bytes,
                "application/json",
                "automation_version",
                &p.av_id,
                "parameter_schema_hash",
            )?;
            staged_refs.push(p_ref);
            let (mode_wf_ids, mode_specs) =
                prepare_mode_publication_specs(&store_exec, &p, &mut staged_refs)?;
            if let Err(e) = insert_publish_prerequisites_tx(
                &store_exec,
                &disc_receipt_id,
                p.auth,
                &p.draft,
                &mode_wf_ids,
            ) {
                retire_cas_refs_blocking(&store_exec, staged_refs);
                return Err(e);
            }
            let req = PublishAutomationVersionRequest {
                command_id: cid,
                request_id: p.req_id,
                authority_generation: p.auth,
                actor_id: p.actor_id,
                draft_id: p.draft.draft_id,
                expected_draft_revision: p.expected_draft_revision,
                automation_version_id: p.av_id,
                registry_version_id: reg_ver_id,
                scope_kind: "project".to_owned(),
                scope_owner_key: p.draft.project_id.to_string(),
                expected_previous_version: p.expected_prev_ver,
                parameter_schema_hash: param_hash,
                author_principal_id: p.principal_id,
                discovery_receipt_id: disc_receipt_id,
                modes: mode_specs,
            };
            let res = store_exec.publish_automation_version(req);
            if res.is_err() {
                retire_cas_refs_blocking(&store_exec, staged_refs);
            }
            res
        })
        .await
        .map_err(|_| {
            internal_ipc_error("Publication version automatisation interrompue", Some(cid))
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    fn prepare_mode_publication_specs(
        store: &UnleashStore,
        p: &PublishExecParams,
        staged_refs: &mut Vec<PublishedObjectReference>,
    ) -> Result<
        (
            Vec<(String, Sha256Digest)>,
            Vec<AutomationModePublicationSpec>,
        ),
        StoreError,
    > {
        let mut mode_wf_ids = Vec::with_capacity(p.draft.supported_modes.len());
        let mut mode_specs = Vec::with_capacity(p.draft.supported_modes.len());
        for mode_str in &p.draft.supported_modes {
            let policy_str = if mode_str == "replay" {
                "forbidden"
            } else {
                "allowed_bounded"
            };
            let wv_id = format!("wv-auto-{}-{mode_str}", p.record_hex);
            let wf_hash = stage_tracked_cas(
                store,
                staged_refs,
                &p.compiled_wf_bytes,
                "workflow_version",
                &wv_id,
                "content_hash",
            )?;
            let driver_bytes = canonicalize_to_vec(&json!({
                "schema_version": 1,
                "entry_id": p.draft.entry_id,
                "mode": mode_str,
                "model_policy": policy_str,
                "workflow_version_id": wv_id,
                "workflow_digest": wf_hash.as_prefixed_str(),
            }))?;
            let driver_hash = stage_tracked_cas(
                store,
                staged_refs,
                &driver_bytes,
                "automation_version_mode",
                &p.av_id,
                "driver_manifest_hash",
            )?;
            let contract_bytes = canonicalize_to_vec(&json!({
                "schema_version": 1,
                "entry_id": p.draft.entry_id,
                "validation_report_id": p.vr_id,
                "evaluation_id": p.eval_id_note,
                "release_notes": p.release_notes,
                "mode": mode_str,
            }))?;
            let contract_hash = stage_tracked_cas(
                store,
                staged_refs,
                &contract_bytes,
                "automation_version_mode",
                &p.av_id,
                "contract_manifest_hash",
            )?;
            mode_wf_ids.push((wv_id.clone(), wf_hash));
            mode_specs.push(AutomationModePublicationSpec {
                automation_mode: mode_str.clone(),
                workflow_version_id: wv_id,
                model_policy: policy_str.to_owned(),
                driver_manifest_hash: driver_hash,
                contract_manifest_hash: contract_hash,
            });
        }
        Ok((mode_wf_ids, mode_specs))
    }

    fn stage_tracked_cas(
        store: &UnleashStore,
        staged_refs: &mut Vec<PublishedObjectReference>,
        bytes: &[u8],
        owner_kind: &str,
        owner_id: &str,
        source_field: &str,
    ) -> Result<Sha256Digest, StoreError> {
        match stage_cas_bytes_blocking(
            store,
            bytes,
            "application/json",
            owner_kind,
            owner_id,
            source_field,
        ) {
            Ok((hash, handle)) => {
                staged_refs.push(handle);
                Ok(hash)
            }
            Err(err) => {
                let to_retire = std::mem::take(staged_refs);
                retire_cas_refs_blocking(store, to_retire);
                Err(err)
            }
        }
    }

    fn insert_publish_prerequisites_tx(
        store: &UnleashStore,
        disc_id: &str,
        auth: AuthorityGeneration,
        draft: &AutomationDraftRecord,
        mode_wf_ids: &[(String, Sha256Digest)],
    ) -> Result<(), StoreError> {
        let disc_id_owned = disc_id.to_owned();
        let auth_str = auth.to_string();
        let draft_hash_str = draft.content_hash.as_prefixed_str();
        let draft_proj_str = draft.project_id.to_string();
        let wf_pairs: Vec<(String, String)> = mode_wf_ids
            .iter()
            .map(|(id, h)| (id.clone(), h.as_prefixed_str()))
            .collect();

        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let t = now.as_i64();
            tx.execute(
                "INSERT OR IGNORE INTO discovery_receipts
                 (discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
                 VALUES (?1, ?2, 'allowed', ?3, ?4)",
                params![disc_id_owned, auth_str, draft_hash_str, t],
            )?;
            for (wv_id, wf_hash_str) in &wf_pairs {
                tx.execute(
                    "INSERT OR IGNORE INTO workflow_versions
                     (workflow_version_id, registry_version_id, schema_version, visibility,
                      content_hash, created_at_ms, publication_project_id)
                     VALUES (?1, NULL, 1, 'published', ?2, ?3, ?4)",
                    params![wv_id, wf_hash_str, t, draft_proj_str],
                )?;
            }
            Ok(())
        })
    }

    async fn cmd_version_lifecycle(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let deprecating = cmd.command_type == "DeprecateAutomationVersion";
        let (av_id_opt, reason, replacement_opt) = if deprecating {
            let p: DeprecateAutomationVersionPayload =
                decode_command_payload(cmd, "Payload DeprecateAutomationVersion invalide")?;
            (p.automation_version_id, p.reason, p.replacement_version_id)
        } else {
            let p: RevokeAutomationVersionPayload =
                decode_command_payload(cmd, "Payload RevokeAutomationVersion invalide")?;
            (p.automation_version_id, p.reason, None)
        };
        if reason.trim().is_empty() {
            return Err(invalid_cmd_err(cid, "reason ne peut pas être vide"));
        }
        let av_id = av_id_opt.unwrap_or_else(|| cmd.aggregate_id.to_string());
        if av_id.trim().is_empty() {
            return Err(invalid_cmd_err(cid, "automation_version_id requis"));
        }
        if let Some(ref rep) = replacement_opt
            && rep == &av_id
        {
            return Err(invalid_cmd_err(
                cid,
                "replacement_version_id ne peut pas référencer la même version",
            ));
        }

        if let Some(rec) = check_replay_scope_and_type(&state.store, session, cmd, auth).await? {
            if let Some(req_proj) = cmd.project_id
                && rec.event_project_id.is_some_and(|p| p != req_proj)
            {
                return Err(StoreError::IdempotencyConflict { command_id: cid }.to_ipc_error());
            }
        } else {
            verify_version_lifecycle_scope(
                &state.store,
                session,
                cmd,
                &av_id,
                replacement_opt.as_deref(),
            )
            .await?;
        }

        let store = Arc::clone(&state.store);
        let expected_registry_revision = cmd.expected_revision;
        let request_id = cmd.request_id;
        let actor_id = session.actor_id.clone();
        let commit = tokio::task::spawn_blocking(move || {
            if deprecating {
                store.deprecate_automation_version(DeprecateAutomationVersionRequest {
                    command_id: cid,
                    request_id,
                    authority_generation: auth,
                    actor_id,
                    automation_version_id: av_id,
                    expected_registry_revision,
                    reason,
                })
            } else {
                store.revoke_automation_version(RevokeAutomationVersionRequest {
                    command_id: cid,
                    request_id,
                    authority_generation: auth,
                    actor_id,
                    automation_version_id: av_id,
                    expected_registry_revision,
                    reason,
                })
            }
        })
        .await
        .map_err(|_| {
            internal_ipc_error("Cycle de vie version automatisation interrompu", Some(cid))
        })?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    async fn verify_version_lifecycle_scope(
        store: &Arc<UnleashStore>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        av_id: &str,
        replacement_opt: Option<&str>,
    ) -> Result<(), IpcError> {
        let cid = cmd.command_id;
        let store_check = Arc::clone(store);
        let av_key = av_id.to_owned();
        let rep_key = replacement_opt.map(ToOwned::to_owned);
        let av_record = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            let ver = store_check.get_automation_version(&av_key)?.value;
            if let Some(rep) = rep_key {
                let _ = store_check.get_automation_version(&rep)?;
            }
            Ok(ver)
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture version automatisation interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

        let owner_project = owner_project_of_version(&av_record)
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        if let Some(owner) = owner_project {
            ensure_command_scope(session, cmd, Some(owner))?;
        } else if session.allowed_projects.is_some() {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::AccessDenied,
                "Session scopée ne peut modifier une version globale",
            ));
        }
        Ok(())
    }

    async fn cmd_learn_automation(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: LearnAutomationPayload =
            decode_command_payload(cmd, "Payload LearnAutomation invalide")?;
        if cmd.aggregate_id.is_nil() {
            return Err(invalid_cmd_err(cid, "aggregate_id nul interdit"));
        }
        if payload.target_ref.trim().is_empty() {
            return Err(invalid_cmd_err(cid, "target_ref ne peut pas être vide"));
        }
        if payload.max_steps == Some(0) {
            return Err(invalid_cmd_err(cid, "max_steps doit être >= 1"));
        }
        let new_draft_id = cmd.aggregate_id.to_string();
        let (owner_project, source_draft_opt) =
            resolve_learn_source_draft(&state.store, session, cmd, &payload).await?;

        let entry_id = source_draft_opt.as_ref().map_or_else(
            || {
                let short = new_draft_id.split('-').next().unwrap_or("learned");
                format!("auto.learn.{short}")
            },
            |src| src.entry_id.clone(),
        );
        let supported_modes = match payload.model_policy {
            ModelPolicy::AllowedBounded => vec!["supervised".to_owned()],
            ModelPolicy::Forbidden => vec!["replay".to_owned()],
        };
        let learned_bytes = build_learn_doc_bytes(&entry_id, &payload, cid)?;

        if let Some(rec) = check_replay_scope_and_type(&state.store, session, cmd, auth).await? {
            return replay_learn_automation(
                state,
                session,
                cmd,
                auth,
                owner_project,
                entry_id,
                supported_modes,
                &learned_bytes,
                source_draft_opt.as_ref(),
                &rec,
            )
            .await;
        }
        if cmd.expected_revision != Revision::INITIAL {
            return Err(StoreError::RevisionConflict {
                current_revision: Revision::INITIAL,
                expected_revision: cmd.expected_revision,
                command_id: Some(cid),
            }
            .to_ipc_error());
        }
        ensure_principal_registered(&state.store, session)
            .await
            .map_err(|e| e.with_command_id(cid))?;

        let commit = execute_learn_automation(
            &state.store,
            LearnExecParams {
                cid,
                req_id: cmd.request_id,
                auth,
                actor_id: session.actor_id.clone(),
                principal_id: session.actor_ref.clone(),
                new_draft_id,
                owner_project,
                entry_id,
                src_run: source_draft_opt.as_ref().and_then(|s| s.source_run_id),
                disc_id: source_draft_opt
                    .as_ref()
                    .and_then(|s| s.discovery_receipt_id.clone()),
                learned_bytes,
                supported_modes,
            },
        )
        .await?;
        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    async fn resolve_learn_source_draft(
        store: &Arc<UnleashStore>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        payload: &LearnAutomationPayload,
    ) -> Result<(ProjectId, Option<AutomationDraftRecord>), IpcError> {
        let cid = cmd.command_id;
        let Some(ref src_draft_id) = payload.draft_id else {
            let owner = ensure_command_scope(session, cmd, None)?;
            return Ok((owner, None));
        };
        let store_ref = Arc::clone(store);
        let did = src_draft_id.clone();
        let src = tokio::task::spawn_blocking(move || store_ref.get_automation_draft(&did))
            .await
            .map_err(|_| internal_ipc_error("Lecture brouillon source interrompue", Some(cid)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
            .value;
        let owner = ensure_command_scope(session, cmd, Some(src.project_id))?;
        if let Some(expected_src_rev) = payload.draft_revision
            && src.revision.as_u64() != expected_src_rev
        {
            return Err(StoreError::RevisionConflict {
                current_revision: src.revision,
                expected_revision: Revision::new(expected_src_rev),
                command_id: Some(cid),
            }
            .to_ipc_error());
        }
        Ok((owner, Some(src)))
    }

    fn build_learn_doc_bytes(
        entry_id: &str,
        payload: &LearnAutomationPayload,
        cid: CommandId,
    ) -> Result<Vec<u8>, IpcError> {
        let learned_doc = json!({
            "schema_version": "unleash.automation-learn.v1",
            "entry_id": entry_id,
            "source_draft_id": payload.draft_id,
            "draft_revision": payload.draft_revision,
            "target_ref": payload.target_ref,
            "provenance_ref": payload.provenance_ref,
            "model_policy": match payload.model_policy {
                ModelPolicy::Forbidden => "forbidden",
                ModelPolicy::AllowedBounded => "allowed_bounded",
            },
            "provider_profile_ref": payload.provider_profile_ref,
            "budget_micros": payload.budget_micros,
            "max_steps": payload.max_steps,
        });
        canonicalize_to_vec(&learned_doc)
            .map_err(|_| internal_ipc_error("Canonisation brouillon learn impossible", Some(cid)))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Rejeu idempotent LearnAutomation regroupant les champs déjà dérivés"
    )]
    async fn replay_learn_automation(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        auth: AuthorityGeneration,
        owner_project: ProjectId,
        entry_id: String,
        supported_modes: Vec<String>,
        learned_bytes: &[u8],
        source_draft_opt: Option<&AutomationDraftRecord>,
        rec: &StoredReplayRecord,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        if rec.event_project_id != Some(owner_project)
            || rec.receipt.aggregate_id != cmd.aggregate_id
        {
            return Err(StoreError::IdempotencyConflict { command_id: cid }.to_ipc_error());
        }
        let req = LearnAutomationRequest {
            command_id: cid,
            request_id: cmd.request_id,
            authority_generation: auth,
            actor_id: session.actor_id.clone(),
            draft_id: cmd.aggregate_id.to_string(),
            project_id: owner_project,
            entry_id,
            source_run_id: source_draft_opt.and_then(|s| s.source_run_id),
            discovery_receipt_id: source_draft_opt.and_then(|s| s.discovery_receipt_id.clone()),
            design_invocation_id: None,
            content_hash: Sha256Digest::from_bytes(learned_bytes),
            supported_modes,
            created_by_principal_id: session.actor_ref.clone(),
        };
        let store = Arc::clone(&state.store);
        let commit = tokio::task::spawn_blocking(move || store.learn_automation(req))
            .await
            .map_err(|_| internal_ipc_error("Rejeu LearnAutomation interrompu", Some(cid)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        publish_command_events(state, &commit.receipt, 1, false, false).await;
        Ok(commit.receipt)
    }

    struct LearnExecParams {
        cid: CommandId,
        req_id: RequestId,
        auth: AuthorityGeneration,
        actor_id: unleash_domain::ActorId,
        principal_id: String,
        new_draft_id: String,
        owner_project: ProjectId,
        entry_id: String,
        src_run: Option<RunId>,
        disc_id: Option<String>,
        learned_bytes: Vec<u8>,
        supported_modes: Vec<String>,
    }

    async fn execute_learn_automation(
        store: &Arc<UnleashStore>,
        p: LearnExecParams,
    ) -> Result<unleash_store::automations::AutomationDraftCommit, IpcError> {
        let cid = p.cid;
        let store_ref = Arc::clone(store);
        tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            check_project_exists_blocking(&store_ref, p.owner_project)?;
            verify_optional_draft_fks(
                &store_ref,
                &p.new_draft_id,
                None,
                p.src_run,
                p.disc_id.as_deref(),
                cid,
            )?;
            let (content_hash, staged_ref) = stage_cas_bytes_blocking(
                &store_ref,
                &p.learned_bytes,
                "application/json",
                "automation_draft",
                &p.new_draft_id,
                "content_hash",
            )?;
            let req = LearnAutomationRequest {
                command_id: cid,
                request_id: p.req_id,
                authority_generation: p.auth,
                actor_id: p.actor_id,
                draft_id: p.new_draft_id,
                project_id: p.owner_project,
                entry_id: p.entry_id,
                source_run_id: p.src_run,
                discovery_receipt_id: p.disc_id,
                design_invocation_id: None,
                content_hash,
                supported_modes: p.supported_modes,
                created_by_principal_id: p.principal_id,
            };
            let res = store_ref.learn_automation(req);
            if res.is_err() {
                retire_cas_refs_blocking(&store_ref, vec![staged_ref]);
            }
            res
        })
        .await
        .map_err(|_| internal_ipc_error("LearnAutomation interrompu", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    async fn cmd_repair_automation(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: RepairAutomationPayload =
            decode_command_payload(cmd, "Payload RepairAutomation invalide")?;
        if cmd.aggregate_id.is_nil() {
            return Err(invalid_cmd_err(cid, "aggregate_id nul interdit"));
        }
        let src_av_id = payload
            .source_automation_version_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid_cmd_err(cid, "source_automation_version_id requis"))?
            .to_owned();
        if let Some(ref r) = payload.reason
            && r.trim().is_empty()
        {
            return Err(invalid_cmd_err(cid, "reason ne peut pas être vide"));
        }

        let (src_ver, project_id, supported_modes) =
            load_repair_source_version(&state.store, session, cmd, &src_av_id).await?;
        let repair_bytes = build_repair_doc_bytes(&src_ver.entry_id, &src_av_id, &payload, cid)?;

        if let Some(rec) = check_replay_scope_and_type(&state.store, session, cmd, auth).await? {
            return replay_repair_automation(
                state,
                session,
                cmd,
                auth,
                project_id,
                src_ver.entry_id,
                src_av_id,
                payload.source_run_id,
                supported_modes,
                &repair_bytes,
                &rec,
            )
            .await;
        }
        if cmd.expected_revision != Revision::INITIAL {
            return Err(StoreError::RevisionConflict {
                current_revision: Revision::INITIAL,
                expected_revision: cmd.expected_revision,
                command_id: Some(cid),
            }
            .to_ipc_error());
        }
        ensure_principal_registered(&state.store, session)
            .await
            .map_err(|e| e.with_command_id(cid))?;

        let commit = execute_repair_automation(
            &state.store,
            RepairExecParams {
                cid,
                req_id: cmd.request_id,
                auth,
                actor_id: session.actor_id.clone(),
                principal_id: session.actor_ref.clone(),
                new_draft_id: cmd.aggregate_id.to_string(),
                project_id,
                entry_id: src_ver.entry_id,
                src_av_id,
                src_run: payload.source_run_id,
                repair_bytes,
                supported_modes,
            },
        )
        .await?;
        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    async fn load_repair_source_version(
        store: &Arc<UnleashStore>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        src_av_id: &str,
    ) -> Result<(AutomationVersionRecord, ProjectId, Vec<String>), IpcError> {
        let cid = cmd.command_id;
        let store_ref = Arc::clone(store);
        let src_key = src_av_id.to_owned();
        let src_ver =
            tokio::task::spawn_blocking(move || store_ref.get_automation_version(&src_key))
                .await
                .map_err(|_| {
                    internal_ipc_error(
                        "Lecture version source RepairAutomation interrompue",
                        Some(cid),
                    )
                })?
                .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?
                .value;

        let owner_opt = owner_project_of_version(&src_ver)
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        let project_id = ensure_command_scope(session, cmd, owner_opt)?;
        let supported_modes = if src_ver.modes.is_empty() {
            vec!["replay".to_owned()]
        } else {
            src_ver
                .modes
                .iter()
                .map(|m| m.automation_mode.as_str().to_owned())
                .collect()
        };
        Ok((src_ver, project_id, supported_modes))
    }

    fn build_repair_doc_bytes(
        entry_id: &str,
        src_av_id: &str,
        payload: &RepairAutomationPayload,
        cid: CommandId,
    ) -> Result<Vec<u8>, IpcError> {
        let evidence_strs: Vec<String> = payload
            .incident_evidence_ids
            .iter()
            .map(ToString::to_string)
            .collect();
        let repair_doc = json!({
            "schema_version": "unleash.automation-repair.v1",
            "entry_id": entry_id,
            "source_automation_version_id": src_av_id,
            "source_report_id": payload.source_report_id,
            "source_run_id": payload.source_run_id,
            "incident_evidence_ids": evidence_strs,
            "mandate_ref": payload.mandate_ref,
            "scope": payload.scope,
            "budget_micros": payload.budget_micros,
            "reason": payload.reason,
        });
        canonicalize_to_vec(&repair_doc)
            .map_err(|_| internal_ipc_error("Canonisation brouillon repair impossible", Some(cid)))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Rejeu idempotent RepairAutomation regroupant les champs déjà dérivés"
    )]
    async fn replay_repair_automation(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
        auth: AuthorityGeneration,
        project_id: ProjectId,
        entry_id: String,
        src_av_id: String,
        source_run_id: Option<RunId>,
        supported_modes: Vec<String>,
        repair_bytes: &[u8],
        rec: &StoredReplayRecord,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        if rec.event_project_id != Some(project_id) || rec.receipt.aggregate_id != cmd.aggregate_id
        {
            return Err(StoreError::IdempotencyConflict { command_id: cid }.to_ipc_error());
        }
        let req = RepairAutomationRequest {
            command_id: cid,
            request_id: cmd.request_id,
            authority_generation: auth,
            actor_id: session.actor_id.clone(),
            draft_id: cmd.aggregate_id.to_string(),
            project_id,
            entry_id,
            source_automation_version_id: src_av_id,
            source_run_id,
            design_invocation_id: None,
            content_hash: Sha256Digest::from_bytes(repair_bytes),
            supported_modes,
            created_by_principal_id: session.actor_ref.clone(),
        };
        let store = Arc::clone(&state.store);
        let commit = tokio::task::spawn_blocking(move || store.repair_automation(req))
            .await
            .map_err(|_| internal_ipc_error("Rejeu RepairAutomation interrompu", Some(cid)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        publish_command_events(state, &commit.receipt, 1, false, false).await;
        Ok(commit.receipt)
    }

    struct RepairExecParams {
        cid: CommandId,
        req_id: RequestId,
        auth: AuthorityGeneration,
        actor_id: unleash_domain::ActorId,
        principal_id: String,
        new_draft_id: String,
        project_id: ProjectId,
        entry_id: String,
        src_av_id: String,
        src_run: Option<RunId>,
        repair_bytes: Vec<u8>,
        supported_modes: Vec<String>,
    }

    async fn execute_repair_automation(
        store: &Arc<UnleashStore>,
        p: RepairExecParams,
    ) -> Result<unleash_store::automations::AutomationDraftCommit, IpcError> {
        let cid = p.cid;
        let store_ref = Arc::clone(store);
        tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            verify_optional_draft_fks(
                &store_ref,
                &p.new_draft_id,
                Some(&p.src_av_id),
                p.src_run,
                None,
                cid,
            )?;
            let (content_hash, staged_ref) = stage_cas_bytes_blocking(
                &store_ref,
                &p.repair_bytes,
                "application/json",
                "automation_draft",
                &p.new_draft_id,
                "content_hash",
            )?;
            let req = RepairAutomationRequest {
                command_id: cid,
                request_id: p.req_id,
                authority_generation: p.auth,
                actor_id: p.actor_id,
                draft_id: p.new_draft_id,
                project_id: p.project_id,
                entry_id: p.entry_id,
                source_automation_version_id: p.src_av_id,
                source_run_id: p.src_run,
                design_invocation_id: None,
                content_hash,
                supported_modes: p.supported_modes,
                created_by_principal_id: p.principal_id,
            };
            let res = store_ref.repair_automation(req);
            if res.is_err() {
                retire_cas_refs_blocking(&store_ref, vec![staged_ref]);
            }
            res
        })
        .await
        .map_err(|_| internal_ipc_error("RepairAutomation interrompu", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    async fn cmd_import_automation_data(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: ImportAutomationDataPayload =
            decode_command_payload(cmd, "Payload ImportAutomationData invalide")?;
        let project_id = ensure_command_scope(session, cmd, None)?;
        let (_, record_hex) = wire_digest_and_hex(cmd)?;
        let data_revision_id = format!("dr-{record_hex}");
        let expected_ref = format!("automation-data:{data_revision_id}");
        if let Some(receipt) =
            check_replay_by_result_ref(state, session, cmd, &expected_ref, auth).await?
        {
            return Ok(receipt);
        }

        let max_rows = match payload.max_rows {
            Some(0) => return Err(invalid_cmd_err(cid, "max_rows doit être >= 1")),
            Some(n) if n > MAX_CSV_ROWS as u64 => {
                return Err(invalid_cmd_err(
                    cid,
                    format!("max_rows dépasse la borne {MAX_CSV_ROWS}"),
                ));
            }
            Some(n) => usize::try_from(n).unwrap_or(MAX_CSV_ROWS),
            None => MAX_CSV_ROWS,
        };
        let separator = match payload.parser_profile.as_deref() {
            None | Some("rfc4180" | "csv_comma") => CsvSeparator::Comma,
            Some("csv_semicolon") => CsvSeparator::Semicolon,
            Some(_) => return Err(invalid_cmd_err(cid, "parser_profile inconnu")),
        };
        let parse_profile = CsvParseProfile {
            separator,
            max_rows,
            ..CsvParseProfile::default()
        };

        let store = Arc::clone(&state.store);
        let params_in = ImportParams {
            cid,
            req_id: cmd.request_id,
            auth,
            actor_id: session.actor_id.clone(),
            project_id,
            data_revision_id,
            source: payload.source,
            sb_opt: payload.source_binding_id,
            parent_opt: payload.parent_data_revision_ref,
            corr_ref: payload.correction_provenance_ref,
            schema_ref: payload.schema_ref,
            parser_profile_name: payload
                .parser_profile
                .unwrap_or_else(|| "rfc4180".to_owned()),
            parse_profile,
        };

        let commit = tokio::task::spawn_blocking(move || {
            import_automation_data_blocking(&store, &params_in)
        })
        .await
        .map_err(|_| internal_ipc_error("ImportAutomationData interrompu", Some(cid)))??;

        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    struct ImportParams {
        cid: CommandId,
        req_id: RequestId,
        auth: AuthorityGeneration,
        actor_id: unleash_domain::ActorId,
        project_id: ProjectId,
        data_revision_id: String,
        source: AutomationDataSource,
        sb_opt: Option<String>,
        parent_opt: Option<String>,
        corr_ref: Option<String>,
        schema_ref: Option<String>,
        parser_profile_name: String,
        parse_profile: CsvParseProfile,
    }

    fn import_automation_data_blocking(
        store: &UnleashStore,
        params_in: &ImportParams,
    ) -> Result<AutomationDataRevisionCommit, IpcError> {
        let cid = params_in.cid;
        let project = store
            .get_project(params_in.project_id)
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
        verify_import_parent_and_binding(store, params_in)?;

        let (bytes, binding_kind, target_ref) =
            read_import_source_bytes(store, &project, &params_in.source, cid)?;
        let csv_rev = import_csv_revision(&bytes, &params_in.parse_profile, None, 1, None)
            .map_err(|err| {
                reason_cmd_err(cid, ReasonCode::AutomationInputInvalid, err.to_string())
            })?;

        let source_binding_id = if let Some(sb) = &params_in.sb_opt {
            sb.clone()
        } else {
            let id_digest = Sha256Digest::from_bytes(
                format!("{}:{binding_kind}:{target_ref}", project.project_id).as_bytes(),
            );
            let sb_id = format!("sb-{}", id_digest.hex());
            insert_default_source_binding(
                store,
                &sb_id,
                params_in.project_id,
                binding_kind,
                &target_ref,
                cid,
            )?;
            sb_id
        };

        let schema_hash = Sha256Digest::from_bytes(
            params_in
                .schema_ref
                .as_deref()
                .unwrap_or("unleash.csv.schema.default.v1")
                .as_bytes(),
        );
        let parser_profile_hash =
            Sha256Digest::from_bytes(params_in.parser_profile_name.as_bytes());
        let content = match params_in.source {
            AutomationDataSource::ClientUpload { .. }
            | AutomationDataSource::ResourceRef { .. } => {
                AutomationDataContent::ExistingLiveObject {
                    content_hash: csv_rev.source_digest,
                }
            }
            _ => AutomationDataContent::RawBytes {
                bytes,
                media_type: "text/csv".to_owned(),
            },
        };
        let row_count = u64::try_from(csv_rev.rows.len()).unwrap_or(0);
        store
            .import_automation_data(ImportAutomationDataRequest {
                command_id: cid,
                request_id: params_in.req_id,
                authority_generation: params_in.auth,
                actor_id: params_in.actor_id.clone(),
                data_revision_id: params_in.data_revision_id.clone(),
                source_binding_id,
                parent_data_revision_id: params_in.parent_opt.clone(),
                correction_provenance_ref: params_in.corr_ref.clone(),
                schema_hash,
                parser_profile_hash,
                content,
                row_count,
            })
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    fn verify_import_parent_and_binding(
        store: &UnleashStore,
        params_in: &ImportParams,
    ) -> Result<(), IpcError> {
        let cid = params_in.cid;
        if let Some(ref parent_id) = params_in.parent_opt {
            let pid_str = parent_id.clone();
            let owner = store
                .read_snapshot(move |conn, _| -> Result<ProjectId, StoreError> {
                    let row: Option<String> = conn
                        .query_row(
                            "SELECT sb.project_id
                             FROM automation_data_revisions adr
                             JOIN source_bindings sb ON sb.source_binding_id = adr.source_binding_id
                             WHERE adr.data_revision_id = ?1",
                            [&pid_str],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let Some(proj_s) = row else {
                        return Err(StoreError::NotFound(format!(
                            "Révision parente introuvable : '{pid_str}'"
                        )));
                    };
                    Ok(proj_s.parse()?)
                })
                .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
            if owner != params_in.project_id {
                return Err(reason_cmd_err(
                    cid,
                    ReasonCode::AccessDenied,
                    "Révision parente hors du projet autorisé",
                ));
            }
        }
        if let Some(ref sb_id) = params_in.sb_opt {
            let sb_key = sb_id.clone();
            let sb_proj = store
                .read_snapshot(move |conn, _| -> Result<ProjectId, StoreError> {
                    let row: Option<String> = conn
                        .query_row(
                            "SELECT project_id FROM source_bindings WHERE source_binding_id = ?1",
                            [&sb_key],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let Some(s) = row else {
                        return Err(StoreError::NotFound(format!(
                            "source_binding introuvable : '{sb_key}'"
                        )));
                    };
                    Ok(s.parse()?)
                })
                .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
            if sb_proj != params_in.project_id {
                return Err(reason_cmd_err(
                    cid,
                    ReasonCode::AccessDenied,
                    "source_binding appartient à un autre projet",
                ));
            }
        }
        Ok(())
    }

    fn insert_default_source_binding(
        store: &UnleashStore,
        sb_id: &str,
        proj_id: ProjectId,
        binding_kind: &str,
        target_ref: &str,
        cid: CommandId,
    ) -> Result<(), IpcError> {
        let sb_owned = sb_id.to_owned();
        let proj_owned = proj_id.to_string();
        let kind_owned = binding_kind.to_owned();
        let target_owned = target_ref.to_owned();
        store
            .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                tx.execute(
                    "INSERT OR IGNORE INTO source_bindings
                     (source_binding_id, project_id, kind, target_ref, state, revision, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, 'active', 1, ?5)",
                    params![
                        sb_owned,
                        proj_owned,
                        kind_owned,
                        target_owned,
                        now.as_i64(),
                    ],
                )?;
                Ok(())
            })
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    fn read_import_source_bytes(
        store: &UnleashStore,
        project: &ProjectRecord,
        source: &AutomationDataSource,
        cmd_id: CommandId,
    ) -> Result<(Vec<u8>, &'static str, String), IpcError> {
        match source {
            AutomationDataSource::ProjectFile { path } => {
                let rel = ValidatedResourcePath::new(path)
                    .map_err(|err| invalid_cmd_err(cmd_id, err.to_string()))?;
                let bytes = read_project_relative_file(project, rel.as_str(), cmd_id)?;
                Ok((bytes, "project_file", rel.as_str().to_owned()))
            }
            AutomationDataSource::ClientUpload {
                byte_length,
                sha256,
            } => {
                if *byte_length > MAX_CSV_BYTES as u64 {
                    return Err(invalid_cmd_err(
                        cmd_id,
                        "Taille de téléversement dépasse 10 MiB",
                    ));
                }
                let rec = store.object_record(*sha256).map_err(|_| {
                    reason_cmd_err(
                        cmd_id,
                        ReasonCode::ClientUploadMismatch,
                        "Objet téléversé introuvable dans le CAS local",
                    )
                })?;
                if rec.state != ObjectState::Live || rec.byte_length != *byte_length {
                    return Err(reason_cmd_err(
                        cmd_id,
                        ReasonCode::ClientUploadMismatch,
                        "Longueur ou état de l'objet CAS téléversé divergent",
                    ));
                }
                let bytes = store.read_verified_object_bytes(*sha256).map_err(|_| {
                    reason_cmd_err(
                        cmd_id,
                        ReasonCode::ClientUploadMismatch,
                        "Lecture vérifiée de l'objet téléversé échouée",
                    )
                })?;
                Ok((bytes, "client_upload", sha256.as_prefixed_str()))
            }
            AutomationDataSource::ResourceRef {
                resource_ref,
                snapshot_id,
            } => {
                let hash = resolve_connector_snapshot_hash(
                    store,
                    project.project_id,
                    resource_ref,
                    snapshot_id.as_deref(),
                    cmd_id,
                )?;
                let bytes = store
                    .read_verified_object_bytes(hash)
                    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd_id)))?;
                if bytes.len() > MAX_CSV_BYTES {
                    return Err(invalid_cmd_err(
                        cmd_id,
                        "Snapshot documentaire dépasse 10 MiB",
                    ));
                }
                Ok((bytes, "connector_resource", resource_ref.clone()))
            }
            _ => Err(invalid_cmd_err(cmd_id, "Source d'import non supportée")),
        }
    }

    fn read_project_relative_file(
        project: &ProjectRecord,
        rel_path: &str,
        cmd_id: CommandId,
    ) -> Result<Vec<u8>, IpcError> {
        let mut roots = Vec::new();
        if let Some(ref primary) = project.primary_root_path {
            roots.push(PathBuf::from(primary));
        }
        for repo in &project.repositories {
            roots.push(PathBuf::from(&repo.root_path));
        }
        for src in &project.sources {
            if src.kind == "directory" || src.kind == "git" || src.kind == "document_folder" {
                roots.push(PathBuf::from(&src.path_or_uri));
            }
        }
        if roots.is_empty() {
            return Err(reason_cmd_err(
                cmd_id,
                ReasonCode::ContractRejected,
                "Aucune racine de fichiers configurée sur le projet",
            ));
        }
        for root in roots {
            let Ok(canon_root) = std::fs::canonicalize(&root) else {
                continue;
            };
            let mut joined = canon_root.clone();
            for segment in rel_path.split('/') {
                joined.push(segment);
            }
            let Ok(canon_file) = std::fs::canonicalize(&joined) else {
                continue;
            };
            if !canon_file.starts_with(&canon_root) {
                return Err(invalid_cmd_err(
                    cmd_id,
                    "Le chemin résolu sort de la racine projet autorisée",
                ));
            }
            if has_forbidden_path_component(&canon_file) {
                return Err(invalid_cmd_err(
                    cmd_id,
                    "Chemin résolu interdit (.claude/ ou .env*)",
                ));
            }
            let meta = std::fs::metadata(&canon_file)
                .map_err(|e| invalid_cmd_err(cmd_id, format!("Fichier illisible : {e}")))?;
            if !meta.is_file() {
                return Err(invalid_cmd_err(cmd_id, "La cible n'est pas un fichier"));
            }
            if meta.len() > MAX_CSV_BYTES as u64 {
                return Err(invalid_cmd_err(
                    cmd_id,
                    "Fichier CSV dépasse la limite de 10 MiB",
                ));
            }
            return std::fs::read(&canon_file)
                .map_err(|e| invalid_cmd_err(cmd_id, format!("Échec lecture fichier : {e}")));
        }
        Err(super::common::not_found_ipc(
            "Fichier projet introuvable sous les racines autorisées",
            Some(cmd_id),
        ))
    }

    fn has_forbidden_path_component(path: &Path) -> bool {
        path.components().any(|comp| {
            if let Component::Normal(part) = comp {
                let s = part.to_string_lossy().to_ascii_lowercase();
                s == ".claude" || s.starts_with(".claude.") || s.starts_with(".env")
            } else {
                false
            }
        })
    }

    fn resolve_connector_snapshot_hash(
        store: &UnleashStore,
        project_id: ProjectId,
        resource_ref: &str,
        snapshot_id: Option<&str>,
        cmd_id: CommandId,
    ) -> Result<Sha256Digest, IpcError> {
        let proj_str = project_id.to_string();
        let res_ref = resource_ref.to_owned();
        let snap_opt = snapshot_id.map(ToOwned::to_owned);
        store
            .read_snapshot(move |conn, _| -> Result<Sha256Digest, StoreError> {
                let row: Option<(String, String, String)> = if let Some(ref sid) = snap_opt {
                    conn.query_row(
                        "SELECT crs.content_hash, crs.capture_consistency, cr.access_state
                         FROM connector_resource_snapshots crs
                         JOIN connector_resources cr ON cr.resource_id = crs.resource_id
                         JOIN connector_assignments ca ON ca.resource_id = cr.resource_id
                         WHERE crs.snapshot_id = ?1
                           AND (crs.resource_id = ?2 OR cr.provider_object_id = ?2)
                           AND ca.owner_type = 'project' AND ca.owner_id = ?3 AND ca.state = 'active'
                         LIMIT 1",
                        params![sid, res_ref, proj_str],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?
                } else {
                    conn.query_row(
                        "SELECT crs.content_hash, crs.capture_consistency, cr.access_state
                         FROM connector_resource_snapshots crs
                         JOIN connector_resources cr ON cr.resource_id = crs.resource_id
                         JOIN connector_assignments ca ON ca.resource_id = cr.resource_id
                         WHERE (crs.resource_id = ?1 OR cr.provider_object_id = ?1)
                           AND ca.owner_type = 'project' AND ca.owner_id = ?2 AND ca.state = 'active'
                         ORDER BY crs.observed_at_ms DESC
                         LIMIT 1",
                        params![res_ref, proj_str],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?
                };
                let Some((hash_str, consistency, access_state)) = row else {
                    return Err(StoreError::ScopeDenied {
                        reason: Some(ReasonCode::AccessDenied),
                        message: "Ressource connecteur absente ou non affectée au projet".to_owned(),
                    });
                };
                if access_state != "accessible" {
                    return Err(StoreError::ScopeDenied {
                        reason: Some(ReasonCode::AccessDenied),
                        message: format!("Accès ressource connecteur refusé ({access_state})"),
                    });
                }
                if consistency != "immutable_version_coherent" {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::ContractRejected),
                        message: "Snapshot connecteur non cohérent pour import déterministe".to_owned(),
                    });
                }
                Ok(hash_str.parse()?)
            })
            .map_err(|e| store_error_to_ipc_error(&e, Some(cmd_id)))
    }

    async fn cmd_validate_automation_data(
        state: &Arc<DaemonRuntimeState>,
        session: &AuthenticatedSession,
        cmd: &CommandEnvelope,
    ) -> Result<CommandReceipt, IpcError> {
        let cid = cmd.command_id;
        let auth = check_authority(&state.store, cmd)?;
        let payload: ValidateAutomationDataPayload =
            decode_command_payload(cmd, "Payload ValidateAutomationData invalide")?;
        if payload.data_revision_id.trim().is_empty()
            || payload.automation_version_id.trim().is_empty()
        {
            return Err(invalid_cmd_err(
                cid,
                "data_revision_id et automation_version_id requis",
            ));
        }
        let (_, record_hex) = wire_digest_and_hex(cmd)?;
        let evaluation_report_id = format!("aer-data-{record_hex}");
        let expected_ref = format!("evaluation-report:{evaluation_report_id}");
        if let Some(receipt) =
            check_replay_by_result_ref(state, session, cmd, &expected_ref, auth).await?
        {
            return Ok(receipt);
        }

        let store_mode = automation_mode_to_store(payload.automation_mode).ok_or_else(|| {
            reason_cmd_err(
                cid,
                ReasonCode::AutomationModePolicyMismatch,
                "Mode d'automatisation non supporté",
            )
        })?;
        let (owner_proj, dr, csv_bytes) = load_validate_data_context(
            &state.store,
            session,
            &payload.data_revision_id,
            &payload.automation_version_id,
            store_mode,
            cmd.project_id,
            cid,
        )
        .await?;

        ensure_command_scope(session, cmd, Some(owner_proj))?;
        if dr.validation_report_id.is_some() {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::TerminalImmutable,
                format!(
                    "La révision '{}' possède déjà un validation_report_id immuable",
                    payload.data_revision_id
                ),
            ));
        }

        // Validation déterministe pure (model_policy = forbidden) sans aucun appel modèle.
        let csv_rev = import_csv_revision(&csv_bytes, &CsvParseProfile::default(), None, 1, None)
            .map_err(|err| {
            reason_cmd_err(cid, ReasonCode::AutomationInputInvalid, err.to_string())
        })?;
        let required_checks = json!({
            "schema_version": 1,
            "automation_version_id": payload.automation_version_id,
            "automation_mode": store_mode.as_str(),
            "model_policy": if store_mode == StoreAutomationMode::Replay { "forbidden" } else { "allowed_bounded" },
            "row_count": csv_rev.rows.len(),
            "normalized_digest": csv_rev.normalized_digest.as_prefixed_str(),
            "parameters": payload.parameters,
        });
        let report_content_hash = canonical_sha256(&required_checks)
            .map_err(|_| internal_ipc_error("Digest validation données impossible", Some(cid)))?;

        let req = ValidateAutomationDataRequest {
            command_id: cid,
            request_id: cmd.request_id,
            authority_generation: auth,
            actor_id: session.actor_id.clone(),
            data_revision_id: payload.data_revision_id,
            evaluation_report_id,
            required_checks,
            judge_policy: "deterministic.csv.v1".to_owned(),
            result: "valid".to_owned(),
            report_content_hash,
        };
        let store_exec = Arc::clone(&state.store);
        let commit = tokio::task::spawn_blocking(move || store_exec.validate_automation_data(req))
            .await
            .map_err(|_| {
                internal_ipc_error("Validation données automatisation interrompue", Some(cid))
            })?
            .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

        publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
        Ok(commit.receipt)
    }

    async fn load_validate_data_context(
        store: &Arc<UnleashStore>,
        session: &AuthenticatedSession,
        data_revision_id: &str,
        automation_version_id: &str,
        store_mode: StoreAutomationMode,
        cmd_proj: Option<ProjectId>,
        cid: CommandId,
    ) -> Result<(ProjectId, AutomationDataRevisionRecord, Vec<u8>), IpcError> {
        let store_ref = Arc::clone(store);
        let dr_id = data_revision_id.to_owned();
        let av_id = automation_version_id.to_owned();
        let allowed = session.allowed_projects.clone();
        tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
            let dr = store_ref.get_automation_data_revision(&dr_id)?.value;
            let sb_key = dr.source_binding_id.clone();
            let sb_proj_str: String = store_ref.read_snapshot(move |conn, _| {
                conn.query_row(
                    "SELECT project_id FROM source_bindings WHERE source_binding_id = ?1",
                    [&sb_key],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)
            })?;
            let sb_proj: ProjectId = sb_proj_str.parse()?;
            if allowed.as_ref().is_some_and(|set| !set.contains(&sb_proj))
                || cmd_proj.is_some_and(|p| p != sb_proj)
            {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: "Révision de données hors périmètre projet autorisé".to_owned(),
                });
            }
            let av = store_ref.get_automation_version(&av_id)?.value;
            if let Some(av_proj) = owner_project_of_version(&av)?
                && (allowed.as_ref().is_some_and(|set| !set.contains(&av_proj))
                    || av_proj != sb_proj)
            {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: "Version d'automatisation hors périmètre projet".to_owned(),
                });
            }
            if av.publication_state == "revoked" {
                return Err(StoreError::CapabilityDenied {
                    reason: ReasonCode::DefinitionRevoked,
                    message: format!("Version d'automatisation '{av_id}' révoquée"),
                });
            }
            if !av.modes.iter().any(|m| m.automation_mode == store_mode) {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::AutomationModePolicyMismatch),
                    message: format!(
                        "Mode '{}' non publié sur la version '{av_id}'",
                        store_mode.as_str()
                    ),
                });
            }
            let bytes = store_ref.read_verified_object_bytes(dr.content_hash)?;
            Ok((sb_proj, dr, bytes))
        })
        .await
        .map_err(|_| internal_ipc_error("Lecture validation données interrompue", Some(cid)))?
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
    }

    fn normalize_supported_modes(
        modes: &[AutomationMode],
        cmd_id: CommandId,
    ) -> Result<Vec<String>, IpcError> {
        if modes.is_empty() {
            return Ok(vec!["replay".to_owned()]);
        }
        let mut out = Vec::with_capacity(modes.len());
        for mode in modes {
            let s = match mode {
                AutomationMode::Replay => "replay".to_owned(),
                AutomationMode::Supervised => "supervised".to_owned(),
                _ => {
                    return Err(reason_cmd_err(
                        cmd_id,
                        ReasonCode::AutomationModePolicyMismatch,
                        "Mode d'automatisation non supporté",
                    ));
                }
            };
            if !out.contains(&s) {
                out.push(s);
            }
        }
        Ok(out)
    }
}
