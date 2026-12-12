// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour les workflows, runs, brouillons, validations, étapes,
//! automations et simulations.

mod automations;
mod common;
mod data;
mod replay_driver;
mod workflows;

pub(crate) use replay_driver::{spawn_mechanical_replay_for_run, wake_mechanical_replays};

use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde_json::Value;
use unleash_domain::{DraftId, Sha256Digest};
use unleash_harness::contract::{
    ExecutionVersionsPin, SchemaCheck, SchemaRuleError, SchemaVerdict, VersionedComponentRef,
    evaluate_schema_rule, validate_contract_profile_value,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, IpcError, QueryEnvelope, QueryResponse, ReasonCode,
    ReceiptState, RetryClass, canonical_sha256, from_json_str_strict,
};
use unleash_store::{
    AggregateKind, CallerAuthority, CallerRole, CommandMutation, CommitOutcome, StoreError,
    UnleashStore, WorkflowEntryContract, WorkflowEntryRulePass,
};

use crate::auth::AuthenticatedSession;
use crate::config::ExecutionVersionsAvailability;
use crate::error::store_error_to_ipc_error;
use crate::workflow_validation_catalogue::{
    local_contract_rules_with_catalog, matches_local_contract_profile_with_availability,
};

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
        "ListWorkflows" => Some(workflows::query_list_workflows(state, session, query).await),
        "GetWorkflowVersion" => {
            Some(workflows::query_workflow_version(state, session, query).await)
        }
        "GetWorkflowSimulation" => {
            Some(workflows::query_workflow_simulation(state, session, query).await)
        }
        "SearchAutomations" => {
            Some(automations::query_search_automations(state, session, query).await)
        }
        "GetAutomationDraft" => {
            Some(automations::query_automation_draft(state, session, query).await)
        }
        "GetAutomationVersion" => {
            Some(automations::query_automation_version(state, session, query).await)
        }
        "GetAutomationEvaluation" => {
            Some(automations::query_automation_evaluation(state, session, query).await)
        }
        "GetAutomationDataRevision" => {
            Some(data::query_automation_data_revision(state, session, query).await)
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
            match commit_workflow_run(
                Arc::clone(&state.store),
                state.supported_execution_versions.clone(),
                session,
                cmd.clone(),
            )
            .await
            {
                Ok((outcome, event_count)) => {
                    let receipt = finish_direct_command(state, outcome, event_count, false).await;
                    if cmd.command_type == "StartRun" {
                        spawn_mechanical_replay_for_run(
                            state,
                            unleash_domain::RunId::from_uuid(cmd.aggregate_id),
                        );
                    }
                    Ok(receipt)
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
        "ImportAutomationData" => Some(data::cmd_import_automation_data(state, session, cmd).await),
        "ValidateAutomationData" => {
            Some(data::cmd_validate_automation_data(state, session, cmd).await)
        }
        _ => {
            if let Some(res) = workflows::try_dispatch_command(state, session, cmd).await {
                return Some(res);
            }
            automations::try_dispatch_command(state, session, cmd).await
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

fn prepare_run_with_sources(
    store: &UnleashStore,
    command: CommandEnvelope,
    caller: CallerAuthority,
) -> Result<CommitOutcome, StoreError> {
    let id = command.command_id;
    store.create_prepared_workflow_run_with_sources(command, caller, |project, path| {
        data::read_project_relative_file(project, path, id)
            .map(|bytes| Sha256Digest::from_bytes(&bytes))
            .map_err(|_| StoreError::InvalidArgument {
                reason: Some(ReasonCode::AutomationInputInvalid),
                message: "source de rapprochement indisponible".to_owned(),
            })
    })
}

async fn commit_workflow_run(
    store: Arc<UnleashStore>,
    availability: ExecutionVersionsAvailability,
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
            prepare_run_with_sources(&store, command, caller).map(|outcome| (outcome, 1))
        } else {
            validate_prepared_run_pinned_execution_versions(&store, &command, &availability)?;
            store.start_prepared_workflow_run_with_contract(command, caller, move |evidence| {
                evaluate_workflow_entry_contract_with_versions(evidence, &availability)
            })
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

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawComponentRef {
    id: String,
    version: u64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExecutionVersionsPin {
    compiler: RawComponentRef,
    evaluator: RawComponentRef,
    validator_catalog: RawComponentRef,
}

impl From<RawExecutionVersionsPin> for ExecutionVersionsPin {
    fn from(raw: RawExecutionVersionsPin) -> Self {
        Self {
            compiler: VersionedComponentRef {
                id: raw.compiler.id,
                version: raw.compiler.version,
            },
            evaluator: VersionedComponentRef {
                id: raw.evaluator.id,
                version: raw.evaluator.version,
            },
            validator_catalog: VersionedComponentRef {
                id: raw.validator_catalog.id,
                version: raw.validator_catalog.version,
            },
        }
    }
}

fn validate_prepared_run_pinned_execution_versions(
    store: &UnleashStore,
    command: &CommandEnvelope,
    availability: &ExecutionVersionsAvailability,
) -> Result<(), StoreError> {
    let run_id = unleash_domain::RunId::from_uuid(command.aggregate_id).to_string();
    let expected_rev = i64::try_from(command.expected_revision.as_u64()).ok();
    let prepared_bundle: Option<String> = store.read_snapshot(|conn, _| {
        let row: Option<(String, String, i64)> = conn
            .query_row(
                "SELECT effective_bundle_hash, state, revision
                   FROM workflow_runs
                  WHERE run_id = ?1",
                [&run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(match row {
            Some((hash, state, rev)) if state == "prepared" && expected_rev == Some(rev) => {
                Some(hash)
            }
            _ => None,
        })
    })?;
    let Some(bundle_hash_str) = prepared_bundle else {
        return Ok(());
    };
    let bundle_hash: Sha256Digest = bundle_hash_str.parse().map_err(|_| {
        StoreError::EvidenceUnavailable(String::from("manifeste de run préparé invalide"))
    })?;
    let bytes = store.read_verified_object_bytes(bundle_hash)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| {
        StoreError::EvidenceUnavailable(String::from("manifeste de run préparé non UTF-8"))
    })?;
    let manifest: Value = from_json_str_strict(text).map_err(|_| {
        StoreError::EvidenceUnavailable(String::from("manifeste de run préparé JSON invalide"))
    })?;
    let Some(bindings) = manifest.get("bindings").and_then(Value::as_object) else {
        return Ok(());
    };
    for binding in bindings.values() {
        if let Some(ev_val) = binding.get("execution_versions") {
            let raw: RawExecutionVersionsPin =
                serde_json::from_value(ev_val.clone()).map_err(|err| {
                    StoreError::EvidenceUnavailable(format!(
                        "versions d'exécution épinglées invalides : {err}"
                    ))
                })?;
            let pin: ExecutionVersionsPin = raw.into();
            let _ = availability.validate_pinned(&pin)?;
        }
        let Some(contracts) = binding.get("contracts").and_then(Value::as_array) else {
            continue;
        };
        for c in contracts {
            let Some(hash_str) = c.get("content_hash").and_then(Value::as_str) else {
                continue;
            };
            let digest: Sha256Digest = hash_str.parse().map_err(|_| {
                StoreError::EvidenceUnavailable(String::from("hash de contrat épinglé invalide"))
            })?;
            let c_bytes = store.read_verified_object_bytes(digest)?;
            let c_text = std::str::from_utf8(&c_bytes).map_err(|_| {
                StoreError::EvidenceUnavailable(String::from("profil de contrat non UTF-8"))
            })?;
            let doc: Value = from_json_str_strict(c_text).map_err(|_| {
                StoreError::EvidenceUnavailable(String::from("profil de contrat JSON invalide"))
            })?;
            if doc.get("schema_version").and_then(Value::as_str)
                == Some("unleash.contract-profile.v1")
            {
                let profile = validate_contract_profile_value(&doc).map_err(|err| {
                    StoreError::EvidenceUnavailable(format!(
                        "profil de contrat épinglé invalide : {err}"
                    ))
                })?;
                let _ = availability.validate_pinned(&profile.execution_versions)?;
            }
        }
    }
    Ok(())
}

fn evaluate_workflow_entry_contract_with_versions(
    evidence: WorkflowEntryContract<'_>,
    availability: &ExecutionVersionsAvailability,
) -> Result<Vec<WorkflowEntryRulePass>, StoreError> {
    let unavailable =
        || StoreError::EvidenceUnavailable("pinned input contract unavailable".into());
    let contract_id = evidence.contract.entry_id.as_str();
    let version = evidence.contract.version;
    let validated_profile =
        validate_contract_profile_value(evidence.profile).map_err(|_| unavailable())?;
    let pinned_catalog = availability.validate_pinned(&validated_profile.execution_versions)?;
    let rules =
        local_contract_rules_with_catalog(evidence.skill, contract_id, version, pinned_catalog)
            .ok_or_else(unavailable)?;
    if !matches_local_contract_profile_with_availability(
        evidence.profile,
        contract_id,
        version,
        evidence.skill,
        rules,
        availability,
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
