// SPDX-License-Identifier: Apache-2.0

use super::super::{
    DaemonRuntimeState, decode_command_payload, internal_ipc_error,
    publish_committed_events_ordered,
};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use unleash_domain::AuthorityGeneration;
use unleash_domain::CommandId;
use unleash_domain::ProjectId;
use unleash_domain::ReceiptId;
use unleash_domain::Revision;
use unleash_domain::RunId;
use unleash_domain::Sha256Digest;
use unleash_domain::TimestampMs;
use unleash_protocol::CommandEnvelope;
use unleash_protocol::CommandReceipt;
use unleash_protocol::IpcError;
use unleash_protocol::ReasonCode;
use unleash_protocol::ReceiptState;
use unleash_protocol::canonical_sha256;
use unleash_protocol::canonicalize_to_vec;
use unleash_protocol::dto::BindRolePayload;
use unleash_protocol::dto::ScopeKind;
use unleash_store::StoreError;
use unleash_store::WriteCriticality;
use unleash_store::registry_studio::PublicationState;
use unleash_store::registry_studio::RegistryScopeKind;
use unleash_store::registry_studio::StudioEntryKind;

use super::primitives::{
    DaemonGuardContext, DirectEventParams, check_daemon_guard_conn, check_direct_replay_tx,
    compute_wire_digest, ensure_active_user_principal_tx, insert_direct_event_and_outbox_tx,
    insert_direct_receipt_last_tx, invalid_cmd, preflight_command_guard,
    read_monotonic_event_now_conn, read_verified_cas_bytes_conn, release_cas_handle,
    stage_cas_handle, tx_publish_cas_handle,
};
use super::studio_helpers::{
    check_registry_read_visibility, deterministic_version_uuid, enforce_registry_read_scope,
    enforce_target_project_visibility, parse_registry_scope, resolve_version_by_uuid_conn,
    scope_precedence_rank,
};

// ============================================================================
// BindRole (F005 / F007 / F019) — transaction writer unique + CAS + outbox
// ============================================================================

#[expect(
    clippy::too_many_lines,
    reason = "Orchestration atomique BindRole (replay check, validation scope/discovery/role/hash, CAS + late binding + outbox + receipt en 1 tx)"
)]
pub(super) async fn cmd_bind_role(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: BindRolePayload =
        decode_command_payload(cmd, "Charge utile BindRole invalide ou champs inconnus")?;
    if payload.slot_id.trim().is_empty() {
        return Err(invalid_cmd(
            cmd.command_id,
            "BindRole exige slot_id non vide",
        ));
    }
    let run_id: RunId = match payload.run_id.as_deref() {
        Some(raw) => raw
            .parse()
            .map_err(|_| invalid_cmd(cmd.command_id, "run_id invalide dans BindRole"))?,
        None if !cmd.aggregate_id.is_nil() => RunId::from_uuid(cmd.aggregate_id),
        None => return Err(invalid_cmd(cmd.command_id, "BindRole exige run_id valide")),
    };

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let availability = state.supported_execution_versions.clone();
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed, num_events) = tokio::task::spawn_blocking(move || {
        enum BindPrepOutcome {
            Replayed(CommandReceipt),
            Stage(Box<PreparedBindPlan>),
        }
        let artifacts_dir = store.config().artifacts_dir.clone();
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                conn,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(BindPrepOutcome::Replayed(replay.receipt));
            }
            let now = read_monotonic_event_now_conn(conn)?;
            let plan = prepare_late_binding_conn(
                conn,
                &artifacts_dir,
                &daemon,
                now,
                &cmd_clone,
                &payload,
                run_id,
                allowed.as_ref(),
                &availability,
            )?;
            Ok(BindPrepOutcome::Stage(Box::new(plan)))
        })?;

        let prepared = match prep {
            BindPrepOutcome::Replayed(r) => return Ok::<_, StoreError>((r, false, 0)),
            BindPrepOutcome::Stage(plan) => *plan,
        };

        let run_str = run_id.to_string();
        let staged = stage_cas_handle(
            &store,
            &prepared.bytes,
            "application/json",
            "workflow_run",
            &run_str,
        )?;
        let staged_tx = staged.clone();
        let artifacts_tx = store.config().artifacts_dir.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &[&run_str])?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false, 0));
            }
            let header = load_bind_run_header_conn(
                tx,
                run_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            let header_proj_str = header.project_id.to_string();
            let _ = check_daemon_guard_conn(tx, &cmd_clone, &[&header_proj_str, &run_str])?;
            if daemon.mode_str != "ready" {
                return Err(StoreError::RecoveryInProgress(String::from(
                    "la liaison tardive exige un daemon prêt",
                )));
            }
            check_bind_run_mutable(&header, cmd_clone.expected_revision, cmd_clone.command_id)?;
            ensure_bind_slot_virgin_conn(tx, run_id, &payload.slot_id, &prepared.slot_nodes)?;
            verify_bind_versions_live_tx(tx, &prepared)?;
            if let Some(ref disc_id) = payload.discovery_receipt_id {
                verify_bind_discovery_receipt_conn(
                    tx,
                    &artifacts_tx,
                    &daemon,
                    now,
                    cmd_clone.command_id,
                    disc_id,
                    header.project_id,
                    &prepared.role_ref,
                    &prepared.role,
                    &payload.slot_id,
                )?;
            }

            ensure_active_user_principal_tx(tx, client_kind, &actor_ref, &actor_id, now)?;

            let source_field = format!("late_binding:{}", payload.slot_id);
            let _ = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "workflow_run",
                &run_str,
                &source_field,
            )?;

            let next_revision = header.revision.next();
            let expected_i64 = i64::try_from(header.revision.as_u64()).map_err(|_| {
                StoreError::InvariantViolation(String::from("workflow run revision overflow"))
            })?;
            let next_i64 = i64::try_from(next_revision.as_u64()).map_err(|_| {
                StoreError::InvariantViolation(String::from("workflow run next revision overflow"))
            })?;
            let updated = tx.execute(
                "UPDATE workflow_runs SET revision = ?1 WHERE run_id = ?2 AND revision = ?3",
                params![next_i64, run_str, expected_i64],
            )?;
            if updated != 1 {
                return Err(StoreError::RevisionConflict {
                    current_revision: header.revision,
                    expected_revision: cmd_clone.expected_revision,
                    command_id: Some(cmd_clone.command_id),
                });
            }

            let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
            let role_bound_event_id = id_gen.new_uuid();
            let first_seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                role_bound_event_id,
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id,
                DirectEventParams {
                    aggregate_type: "workflow_run",
                    aggregate_id: &run_str,
                    aggregate_revision: next_revision,
                    event_ordinal: 0,
                    event_type: "RoleBound",
                    project_id: Some(header.project_id),
                    sensitivity: "project",
                    payload: &json!({
                        "run_id": run_id,
                        "slot_id": payload.slot_id,
                        "role_version_id": prepared.role.id,
                        "entry_skill_version_id": prepared.entry_skill.id,
                        "bound_versions_hash": prepared.bound_versions_hash,
                    }),
                    outbox_destinations: &["clients", "harness"],
                },
            )?;
            let mut last_seq = first_seq;
            for (idx, skill) in prepared.skills.iter().enumerate() {
                let ord = i64::try_from(idx + 1).map_err(|_| {
                    StoreError::InvariantViolation(String::from(
                        "skill binding event ordinal overflow",
                    ))
                })?;
                last_seq = insert_direct_event_and_outbox_tx(
                    tx,
                    &daemon,
                    &consumer_ver,
                    now,
                    id_gen.new_uuid(),
                    &actor_ref,
                    &actor_id,
                    &cmd_clone,
                    receipt_id,
                    DirectEventParams {
                        aggregate_type: "workflow_run",
                        aggregate_id: &run_str,
                        aggregate_revision: next_revision,
                        event_ordinal: ord,
                        event_type: "SkillBound",
                        project_id: Some(header.project_id),
                        sensitivity: "project",
                        payload: &json!({
                            "run_id": run_id,
                            "slot_id": payload.slot_id,
                            "skill_version_id": skill.id,
                            "content_hash": skill.content_hash,
                            "is_entry_skill": skill.id == prepared.entry_skill.id,
                        }),
                        outbox_destinations: &["clients", "harness"],
                    },
                )?;
            }

            tx.execute(
                "INSERT INTO registry_bindings(run_id, slot_id, bound_versions_hash, bound_event_id, state)
                 VALUES(?1, ?2, ?3, ?4, 'bound')",
                params![
                    run_str,
                    payload.slot_id,
                    prepared.bound_versions_hash.to_string(),
                    role_bound_event_id.to_string(),
                ],
            )?;

            let total_events = 1_usize.saturating_add(prepared.skills.len());
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id,
                wire_digest,
                run_id.as_uuid(),
                next_revision,
                ReceiptState::Completed,
                Some(first_seq),
                Some(last_seq),
                Some(format!("binding:{}:{}", run_id, payload.slot_id)),
            )?;
            Ok((receipt, true, total_events))
        });

        match &tx_res {
            Ok((_, true, _)) => {}
            _ => release_cas_handle(&store, &staged),
        }
        tx_res
    })
    .await
    .map_err(|_| internal_ipc_error("BindRole interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            num_events,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

// ============================================================================
// Helpers Liaison Tardive BindRole (F005 / F007)
// ============================================================================

struct BindRunHeader {
    project_id: ProjectId,
    project_state: String,
    mission_id: String,
    mission_state: String,
    workflow_version_id: String,
    definition_hash: Sha256Digest,
    effective_bundle_hash: Sha256Digest,
    state: String,
    revision: Revision,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BindVersionRef {
    id: String,
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<BindRegistryScope>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BindRegistryScope {
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_id: Option<String>,
}

impl BindRegistryScope {
    fn owner(&self) -> Option<&str> {
        self.owner_id
            .as_deref()
            .or_else(|| (self.kind == "global").then_some("global"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
enum BindWorkflowLevel {
    N,
    #[serde(rename = "N+1")]
    NPlusOne,
    #[serde(rename = "N+2")]
    NPlusTwo,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BindRegistryVersion {
    #[serde(rename = "registry_version_id")]
    id: String,
    content_hash: Sha256Digest,
    scope: BindRegistryScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BindExecutionVersionPin {
    id: String,
    version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BindExecutionVersionsPin {
    compiler: BindExecutionVersionPin,
    evaluator: BindExecutionVersionPin,
    validator_catalog: BindExecutionVersionPin,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum BindRunBinding {
    Bound {
        role: BindRegistryVersion,
        entry_skill: Box<BindRegistryVersion>,
        skills: Vec<BindRegistryVersion>,
        contracts: Vec<BindRegistryVersion>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution_versions: Option<Box<BindExecutionVersionsPin>>,
    },
    Unbound {
        level: BindWorkflowLevel,
        capability_ceiling: Vec<String>,
        contract_profile: BindVersionRef,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindExecutionScope {
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    scope_id: String,
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    scope_revision: Revision,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindRunPlan {
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    schema_version: u32,
    workflow_version_id: String,
    definition_hash: Sha256Digest,
    mission_id: unleash_domain::MissionId,
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    mission_revision: Revision,
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    scope_manifest_hash: Sha256Digest,
    #[expect(dead_code, reason = "Désérialisation stricte du plan engagé")]
    scopes: BTreeMap<String, BindExecutionScope>,
    #[serde(default, rename = "reconciliation_sources")]
    _reconciliation_sources: BTreeMap<String, Sha256Digest>,
    bindings: BTreeMap<String, BindRunBinding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BindRoleDoc {
    schema_version: String,
    #[serde(rename = "role_id")]
    id: String,
    version: u32,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    name: Option<String>,
    scope: BindRegistryScope,
    level: Option<BindWorkflowLevel>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    objective: Option<String>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    responsibilities: Vec<String>,
    entry_skill: BindVersionRef,
    skills: Vec<BindVersionRef>,
    contracts: Vec<BindVersionRef>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    model_policy: Option<Value>,
    #[serde(default)]
    requested_capabilities: Vec<String>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    permission_constraints: Option<Value>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    context_policy: Option<Value>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    scope_policy: Option<Value>,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "Champ canonique du schéma unleash.role.v1 accepté par deny_unknown_fields"
    )]
    provenance: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindSkillContractDoc {
    contract_id: String,
    version: u32,
    #[serde(default)]
    rules: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindSkillDoc {
    schema_version: String,
    skill_id: String,
    version: u32,
    scope: Value,
    name: String,
    description: String,
    instructions: String,
    input_schema: Value,
    output_schema: Value,
    #[serde(default)]
    requested_capabilities: Vec<String>,
    #[serde(default)]
    tools: Vec<Value>,
    #[serde(default)]
    resources: Vec<Value>,
    acl: Value,
    evaluation_policy: Value,
    contract: BindSkillContractDoc,
    provenance: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindProfileRequiredRule {
    id: String,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindContractProfileDoc {
    schema_version: String,
    profile_id: String,
    version: u32,
    canonicalization: String,
    #[serde(default)]
    allowed_extension_validators: Vec<String>,
    input_schema_sha256: String,
    output_schema_sha256: String,
    #[serde(default)]
    required_rules: Vec<BindProfileRequiredRule>,
    execution_versions: BindExecutionVersionsPin,
}

struct PreparedBindPlan {
    slot_nodes: Vec<String>,
    role_ref: BindVersionRef,
    role: BindRegistryVersion,
    entry_skill: BindRegistryVersion,
    skills: Vec<BindRegistryVersion>,
    contracts: Vec<BindRegistryVersion>,
    bytes: Vec<u8>,
    bound_versions_hash: Sha256Digest,
}

fn load_bind_run_header_conn(
    conn: &Connection,
    run_id: RunId,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<BindRunHeader, StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let row: Option<(
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
    )> = conn
        .query_row(
            "SELECT m.project_id, p.state, r.mission_id, m.state, r.workflow_version_id,
                    wv.content_hash, r.effective_bundle_hash, r.state, r.revision
               FROM workflow_runs r
               JOIN missions m ON m.mission_id = r.mission_id
               JOIN projects p ON p.project_id = m.project_id
               JOIN workflow_versions wv ON wv.workflow_version_id = r.workflow_version_id
              WHERE r.run_id = ?1",
            [run_id.to_string()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            },
        )
        .optional()?;
    let Some((
        project_str,
        project_state,
        mission_id,
        mission_state,
        workflow_version_id,
        def_hash_str,
        bundle_hash_str,
        state,
        raw_revision,
    )) = row
    else {
        return Err(StoreError::NotFound(String::from(
            "run de workflow introuvable",
        )));
    };
    let project_id: ProjectId = project_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("missions.project_id invalide en base"))
    })?;
    enforce_target_project_visibility(
        Some(project_id),
        explicit_project,
        allowed,
        "run de workflow introuvable",
    )?;
    let rev_val = u64::try_from(raw_revision)
        .map_err(|_| StoreError::StorageCorrupt(String::from("workflow_runs.revision négative")))?;
    let def_hash: Sha256Digest = def_hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("workflow_versions.content_hash invalide"))
    })?;
    let bundle_hash: Sha256Digest = bundle_hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("workflow_runs.effective_bundle_hash invalide"))
    })?;
    Ok(BindRunHeader {
        project_id,
        project_state,
        mission_id,
        mission_state,
        workflow_version_id,
        definition_hash: def_hash,
        effective_bundle_hash: bundle_hash,
        state,
        revision: Revision::new(rev_val),
    })
}

fn check_bind_run_mutable(
    header: &BindRunHeader,
    expected_revision: Revision,
    command_id: CommandId,
) -> Result<(), StoreError> {
    if header.project_state != "active"
        || !matches!(header.mission_state.as_str(), "ready" | "active")
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: String::from("projet ou mission inactif : liaison tardive interdite"),
        });
    }
    if matches!(
        header.state.as_str(),
        "cancelling" | "succeeded" | "failed" | "cancelled"
    ) {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::TerminalImmutable),
            message: String::from("run terminal ou en annulation : liaison tardive interdite"),
        });
    }
    if header.revision != expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: header.revision,
            expected_revision,
            command_id: Some(command_id),
        });
    }
    Ok(())
}

fn ensure_bind_slot_virgin_conn(
    conn: &Connection,
    run_id: RunId,
    slot_id: &str,
    slot_nodes: &[String],
) -> Result<(), StoreError> {
    let run_str = run_id.to_string();
    let already_bound: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM registry_bindings WHERE run_id = ?1 AND slot_id = ?2)",
        params![run_str, slot_id],
        |row| row.get(0),
    )?;
    if already_bound {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::BindingAlreadyEngaged),
            message: String::from("emplacement late déjà lié sur ce run"),
        });
    }
    for node_id in slot_nodes {
        let activated: bool = conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM step_instances WHERE run_id = ?1 AND definition_node_id = ?2
             )",
            params![run_str, node_id],
            |row| row.get(0),
        )?;
        if activated {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::BindingAlreadyEngaged),
                message: String::from("emplacement late déjà activé par une étape"),
            });
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Validation complète liaison tardive BindRole avant stage CAS et transaction writer"
)]
#[expect(
    clippy::too_many_lines,
    reason = "Résolution de rôle, skills, contrats, profil contractuel v1 et hash bound_versions_hash"
)]
fn prepare_late_binding_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    daemon: &DaemonGuardContext,
    now: TimestampMs,
    cmd: &CommandEnvelope,
    payload: &BindRolePayload,
    run_id: RunId,
    allowed: Option<&HashSet<ProjectId>>,
    availability: &crate::config::ExecutionVersionsAvailability,
) -> Result<PreparedBindPlan, StoreError> {
    let header = load_bind_run_header_conn(conn, run_id, cmd.project_id, allowed)?;
    let proj_str = header.project_id.to_string();
    let run_str = run_id.to_string();
    let _ = check_daemon_guard_conn(conn, cmd, &[&proj_str, &run_str])?;
    if daemon.mode_str != "ready" {
        return Err(StoreError::RecoveryInProgress(String::from(
            "la liaison tardive exige un daemon prêt",
        )));
    }
    check_bind_run_mutable(&header, cmd.expected_revision, cmd.command_id)?;

    let has_bundle_ref: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM object_references
             WHERE owner_kind = 'workflow_run' AND owner_id = ?1
               AND source_field = 'effective_bundle_hash'
               AND object_hash = ?2 AND state = 'live'
         )",
        params![run_str, header.effective_bundle_hash.as_prefixed_str()],
        |r| r.get(0),
    )?;
    if !has_bundle_ref {
        return Err(StoreError::EvidenceUnavailable(String::from(
            "manifeste effective_bundle_hash du run indisponible",
        )));
    }
    let plan_bytes =
        read_verified_cas_bytes_conn(conn, artifacts_dir, header.effective_bundle_hash)?;
    let plan: BindRunPlan = serde_json::from_slice(&plan_bytes).map_err(|e| {
        StoreError::StorageCorrupt(format!("effective_bundle_hash JSON corrompu : {e}"))
    })?;
    if plan.mission_id.to_string() != header.mission_id
        || plan.workflow_version_id != header.workflow_version_id
        || plan.definition_hash != header.definition_hash
    {
        return Err(StoreError::StorageCorrupt(String::from(
            "manifeste effective_bundle_hash incohérent avec le run",
        )));
    }

    let (slot_level, ceiling, contract_profile) = match plan.bindings.get(&payload.slot_id) {
        Some(BindRunBinding::Unbound {
            level,
            capability_ceiling,
            contract_profile,
        }) => (level, capability_ceiling, contract_profile),
        Some(BindRunBinding::Bound { .. }) => {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::BindingAlreadyEngaged),
                message: String::from("emplacement déjà fixé dans le plan du run"),
            });
        }
        None => {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("emplacement slot_id inconnu dans le workflow"),
            });
        }
    };

    ensure_bind_slot_virgin_conn(conn, run_id, &payload.slot_id, &[])?;
    let def_bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, header.definition_hash)?;
    let def: Value = serde_json::from_slice(&def_bytes).map_err(|e| {
        StoreError::StorageCorrupt(format!("définition workflow JSON corrompue : {e}"))
    })?;
    let slot_nodes = task_nodes_for_slot(&def, &payload.slot_id);
    ensure_bind_slot_virgin_conn(conn, run_id, &payload.slot_id, &slot_nodes)?;

    let role_ver_ref = resolve_bind_role_ref_conn(conn, header.project_id, payload, allowed)?;

    let role_ver =
        resolve_bind_registry_version_conn(conn, header.project_id, "role", &role_ver_ref)?;
    if let Some(vid) = payload.role_version_id
        && deterministic_version_uuid(&role_ver.id) != vid.as_uuid()
        && role_ver.id != vid.as_uuid().to_string()
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("role_version_id diverge de role_ref"),
        });
    }

    if let Some(ref disc_id) = payload.discovery_receipt_id {
        verify_bind_discovery_receipt_conn(
            conn,
            artifacts_dir,
            daemon,
            now,
            cmd.command_id,
            disc_id,
            header.project_id,
            &role_ver_ref,
            &role_ver,
            &payload.slot_id,
        )?;
    }

    let role_bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, role_ver.content_hash)?;
    let role_doc: BindRoleDoc = serde_json::from_slice(&role_bytes)
        .map_err(|e| StoreError::StorageCorrupt(format!("document de rôle CAS corrompu : {e}")))?;
    if role_doc.schema_version != "unleash.role.v1"
        || role_doc.id != role_ver_ref.id
        || role_doc.version != role_ver_ref.version
        || role_doc.scope.kind != role_ver.scope.kind
        || role_doc.scope.owner() != role_ver.scope.owner()
        || role_doc.contracts.is_empty()
        || !role_doc.skills.contains(&role_doc.entry_skill)
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("le contenu du rôle publié diverge de ses coordonnées"),
        });
    }

    let skills = role_doc
        .skills
        .iter()
        .map(|r| resolve_bind_registry_version_conn(conn, header.project_id, "skill", r))
        .collect::<Result<Vec<_>, _>>()?;
    let entry_skill = resolve_bind_registry_version_conn(
        conn,
        header.project_id,
        "skill",
        &role_doc.entry_skill,
    )?;
    let contracts = role_doc
        .contracts
        .iter()
        .map(|r| resolve_bind_registry_version_conn(conn, header.project_id, "contract", r))
        .collect::<Result<Vec<_>, _>>()?;

    for skill_uuid in &payload.skill_version_ids {
        let rec = resolve_version_by_uuid_conn(conn, StudioEntryKind::Skill, *skill_uuid)?;
        enforce_registry_read_scope(
            conn,
            rec.scope_kind,
            &rec.scope_owner_key,
            Some(header.project_id),
            allowed,
        )?;
        if rec.publication_state == PublicationState::Revoked {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::DefinitionRevoked,
                message: String::from("version de skill révoquée"),
            });
        }
        if !skills.iter().any(|s| s.id == rec.registry_version_id) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: String::from("skill_version_ids hors des dépendances du rôle"),
            });
        }
    }

    let execution_versions = verify_late_slot_compatibility_conn(
        conn,
        artifacts_dir,
        header.project_id,
        (slot_level, ceiling, contract_profile),
        (&role_doc, &entry_skill, &skills, &contracts),
        availability,
    )?;

    let binding = BindRunBinding::Bound {
        role: role_ver.clone(),
        entry_skill: Box::new(entry_skill.clone()),
        skills: skills.clone(),
        contracts: contracts.clone(),
        execution_versions: Some(Box::new(execution_versions)),
    };
    let bytes = canonicalize_to_vec(&binding)?;
    let bound_versions_hash = Sha256Digest::from_bytes(&bytes);
    if let Some(exp_hash) = payload.bound_versions_hash
        && exp_hash != bound_versions_hash
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::PublicationConflict),
            message: String::from("bound_versions_hash diverge des versions résolues"),
        });
    }

    Ok(PreparedBindPlan {
        slot_nodes,
        role_ref: role_ver_ref,
        role: role_ver,
        entry_skill,
        skills,
        contracts,
        bytes,
        bound_versions_hash,
    })
}

fn resolve_bind_role_ref_conn(
    conn: &Connection,
    project_id: ProjectId,
    payload: &BindRolePayload,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<BindVersionRef, StoreError> {
    if let Some(ref role_ref) = payload.role_ref {
        if role_ref.id.trim().is_empty() || role_ref.version == 0 {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("role_ref.id et version >= 1 requis"),
            });
        }
        let scope_kind = match role_ref.scope.kind {
            ScopeKind::Global => "global",
            ScopeKind::Project => "project",
            ScopeKind::Repository => "repository",
            _ => {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("portée role_ref invalide"),
                });
            }
        };
        let sk = parse_registry_scope(scope_kind)?;
        let owner_id = if sk == RegistryScopeKind::Global {
            String::from("global")
        } else {
            role_ref.scope.owner_id.clone()
        };
        enforce_registry_read_scope(conn, sk, &owner_id, Some(project_id), allowed)?;
        return Ok(BindVersionRef {
            id: role_ref.id.clone(),
            version: role_ref.version,
            scope: Some(BindRegistryScope {
                kind: String::from(scope_kind),
                owner_id: (scope_kind != "global").then_some(role_ref.scope.owner_id.clone()),
            }),
        });
    }
    if let Some(vid) = payload.role_version_id {
        let rec = resolve_version_by_uuid_conn(conn, StudioEntryKind::Role, vid)?;
        enforce_registry_read_scope(
            conn,
            rec.scope_kind,
            &rec.scope_owner_key,
            Some(project_id),
            allowed,
        )?;
        let ver_u32 = u32::try_from(rec.version).map_err(|_| {
            StoreError::StorageCorrupt(String::from("registry_versions.version hors bornes"))
        })?;
        return Ok(BindVersionRef {
            id: rec.entry_id,
            version: ver_u32,
            scope: Some(BindRegistryScope {
                kind: rec.scope_kind.as_str().to_owned(),
                owner_id: (rec.scope_kind != RegistryScopeKind::Global)
                    .then_some(rec.scope_owner_key),
            }),
        });
    }
    Err(StoreError::InvalidArgument {
        reason: None,
        message: String::from("role_ref ou role_version_id requis pour BindRole"),
    })
}

fn resolve_bind_registry_version_conn(
    conn: &Connection,
    project: ProjectId,
    kind: &str,
    reference: &BindVersionRef,
) -> Result<BindRegistryVersion, StoreError> {
    let req_kind = reference.scope.as_ref().map(|s| s.kind.as_str());
    let req_owner = reference.scope.as_ref().and_then(BindRegistryScope::owner);
    if reference.id.trim().is_empty()
        || reference.version == 0
        || (req_kind.is_some() && req_owner.is_none())
    {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("référence de version de registre invalide"),
        });
    }
    let version_i64 = i64::from(reference.version);
    let mut stmt = conn.prepare(
        "SELECT v.registry_version_id, v.content_hash, v.scope_kind, v.scope_owner_key, v.publication_state
           FROM registry_versions v
           JOIN object_records o ON o.object_hash = v.content_hash AND o.state = 'live'
           JOIN object_references rr ON rr.object_hash = o.object_hash
             AND rr.owner_kind = 'registry_version' AND rr.owner_id = v.registry_version_id
             AND rr.source_field = 'content_hash' AND rr.state = 'live'
          WHERE v.entry_kind = ?1 AND v.entry_id = ?2 AND v.version = ?3
            AND (?4 IS NULL OR (v.scope_kind = ?4 AND v.scope_owner_key = ?5))",
    )?;
    let rows = stmt
        .query_map(
            params![kind, reference.id, version_i64, req_kind, req_owner],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let mut visible = Vec::new();
    for row in rows {
        let sk = parse_registry_scope(&row.2)?;
        if check_registry_read_visibility(conn, sk, &row.3, Some(project), None)? {
            visible.push((scope_precedence_rank(sk), row));
        }
    }
    let Some(best_rank) = visible.iter().map(|(rank, _)| *rank).min() else {
        return Err(StoreError::EvidenceUnavailable(String::from(
            "version publiée requise absente ou ambiguë",
        )));
    };
    let best: Vec<_> = visible
        .into_iter()
        .filter(|(rank, _)| *rank == best_rank)
        .map(|(_, row)| row)
        .collect();
    let [(id, hash_str, scope_kind, scope_owner, pub_state)] = best.as_slice() else {
        return Err(StoreError::EvidenceUnavailable(String::from(
            "version publiée requise absente ou ambiguë",
        )));
    };
    if pub_state == "revoked" {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::DefinitionRevoked,
            message: String::from("version de registre révoquée"),
        });
    }
    if pub_state != "published" {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("la liaison tardive exige une version publiée"),
        });
    }
    let content_hash: Sha256Digest = hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("registry_versions.content_hash invalide"))
    })?;
    Ok(BindRegistryVersion {
        id: id.clone(),
        content_hash,
        scope: BindRegistryScope {
            kind: scope_kind.clone(),
            owner_id: (scope_kind != "global").then(|| scope_owner.clone()),
        },
    })
}

fn verify_late_slot_compatibility_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    project_id: ProjectId,
    (slot_level, ceiling, contract_profile): (&BindWorkflowLevel, &[String], &BindVersionRef),
    (role_doc, entry_skill, skills, contracts): (
        &BindRoleDoc,
        &BindRegistryVersion,
        &[BindRegistryVersion],
        &[BindRegistryVersion],
    ),
    availability: &crate::config::ExecutionVersionsAvailability,
) -> Result<BindExecutionVersionsPin, StoreError> {
    if role_doc.level.as_ref() != Some(slot_level) {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("le niveau du rôle candidat ne correspond pas au slot late"),
        });
    }
    let allowed_caps: BTreeSet<&str> = ceiling.iter().map(String::as_str).collect();
    for cap in &role_doc.requested_capabilities {
        if !allowed_caps.contains(cap.as_str()) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("capacité du rôle supérieure au plafond du slot"),
            });
        }
    }
    for skill in skills {
        let skill_doc = load_verified_bind_skill_doc(conn, artifacts_dir, skill)?;
        for cap in &skill_doc.requested_capabilities {
            if !allowed_caps.contains(cap.as_str()) {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::IncompatibleRole),
                    message: String::from("capacité de skill supérieure au plafond du slot"),
                });
            }
        }
    }
    for c in contracts {
        let _ = read_verified_cas_bytes_conn(conn, artifacts_dir, c.content_hash)?;
    }

    let profile_ver =
        resolve_bind_registry_version_conn(conn, project_id, "contract", contract_profile)?;
    let profile_bytes =
        read_verified_cas_bytes_conn(conn, artifacts_dir, profile_ver.content_hash)?;
    let profile: BindContractProfileDoc =
        serde_json::from_slice(&profile_bytes).map_err(|_| StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("profil contractuel de slot illisible"),
        })?;
    let versions_ok = !profile.execution_versions.compiler.id.trim().is_empty()
        && profile.execution_versions.compiler.version >= 1
        && !profile.execution_versions.evaluator.id.trim().is_empty()
        && profile.execution_versions.evaluator.version >= 1
        && !profile
            .execution_versions
            .validator_catalog
            .id
            .trim()
            .is_empty()
        && profile.execution_versions.validator_catalog.version >= 1;
    if profile.schema_version != "unleash.contract-profile.v1"
        || profile.canonicalization != "RFC8785"
        || profile.profile_id != contract_profile.id
        || profile.version != contract_profile.version
        || profile.required_rules.is_empty()
        || profile.required_rules.len() > 128
        || !versions_ok
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("profil contractuel late slot non pris en charge"),
        });
    }
    let pinned_exec = unleash_harness::contract::ExecutionVersionsPin {
        compiler: unleash_harness::contract::VersionedComponentRef {
            id: profile.execution_versions.compiler.id.clone(),
            version: profile.execution_versions.compiler.version,
        },
        evaluator: unleash_harness::contract::VersionedComponentRef {
            id: profile.execution_versions.evaluator.id.clone(),
            version: profile.execution_versions.evaluator.version,
        },
        validator_catalog: unleash_harness::contract::VersionedComponentRef {
            id: profile.execution_versions.validator_catalog.id.clone(),
            version: profile.execution_versions.validator_catalog.version,
        },
    };
    let _ = availability.validate_pinned(&pinned_exec)?;
    let entry_doc = load_verified_bind_skill_doc(conn, artifacts_dir, entry_skill)?;
    if canonical_sha256(&entry_doc.input_schema)?.hex() != profile.input_schema_sha256
        || canonical_sha256(&entry_doc.output_schema)?.hex() != profile.output_schema_sha256
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from(
                "schéma d'entrée/sortie du skill d'entrée diverge du profil contractuel",
            ),
        });
    }
    verify_bind_skill_contract_rules(&profile, &entry_doc.contract.rules)?;
    Ok(profile.execution_versions)
}

fn load_verified_bind_skill_doc(
    conn: &Connection,
    artifacts_dir: &Path,
    skill: &BindRegistryVersion,
) -> Result<BindSkillDoc, StoreError> {
    let coords: Option<(String, i64)> = conn
        .query_row(
            "SELECT entry_id, version FROM registry_versions
              WHERE registry_version_id = ?1 AND entry_kind = 'skill'",
            [&skill.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((entry_id, raw_version)) = coords else {
        return Err(StoreError::EvidenceUnavailable(String::from(
            "version de skill indisponible",
        )));
    };
    let entry_version = u32::try_from(raw_version).map_err(|_| {
        StoreError::StorageCorrupt(String::from("registry_versions.version skill invalide"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, skill.content_hash)?;
    let doc: BindSkillDoc =
        serde_json::from_slice(&bytes).map_err(|_| StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("document skill candidat non conforme au schéma"),
        })?;
    if doc.schema_version != "unleash.skill.v1"
        || doc.skill_id != entry_id
        || doc.version != entry_version
        || doc.name.trim().is_empty()
        || doc.description.trim().is_empty()
        || doc.instructions.trim().is_empty()
        || doc.contract.contract_id.trim().is_empty()
        || doc.contract.version == 0
        || !doc.scope.is_object()
        || !doc.acl.is_object()
        || !doc.evaluation_policy.is_object()
        || !doc.provenance.is_object()
        || doc.tools.len() > 64
        || doc.resources.len() > 128
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("document skill candidat incompatible avec son identité"),
        });
    }
    Ok(doc)
}

fn verify_bind_skill_contract_rules(
    profile: &BindContractProfileDoc,
    rules: &[Value],
) -> Result<(), StoreError> {
    if rules.is_empty() || rules.len() > 128 {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::IncompatibleRole),
            message: String::from("nombre de règles contractuelles du skill hors bornes 1..=128"),
        });
    }
    let mut seen_ids = BTreeSet::new();
    for rule in rules {
        let Some(rule_id) = rule
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
        else {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("règle contractuelle sans identifiant"),
            });
        };
        if !seen_ids.insert(rule_id) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("identifiant de règle contractuelle en double"),
            });
        }
    }
    let mut required_ids = BTreeSet::new();
    for req_rule in &profile.required_rules {
        let req_id = req_rule.id.as_str();
        if !required_ids.insert(req_id) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("règle requise dupliquée dans le profil"),
            });
        }
        let Some(candidate_rule) = rules
            .iter()
            .find(|rule| rule.get("id").and_then(Value::as_str) == Some(req_id))
        else {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("règle contractuelle requise absente"),
            });
        };
        if canonical_sha256(candidate_rule)?.hex() != req_rule.sha256 {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("empreinte d'une règle contractuelle diverge du profil"),
            });
        }
    }
    for rule in rules {
        let rule_id = rule.get("id").and_then(Value::as_str).unwrap_or_default();
        if required_ids.contains(rule_id) {
            continue;
        }
        let severity_ok = rule.get("severity").and_then(Value::as_str) == Some("required");
        let on_unknown_ok = matches!(
            rule.get("on_unknown").and_then(Value::as_str),
            Some("block" | "fail")
        );
        let validator_ok = rule
            .get("validator")
            .and_then(Value::as_str)
            .is_some_and(|v| {
                profile
                    .allowed_extension_validators
                    .iter()
                    .any(|allowed| allowed == v)
            });
        if !severity_ok || !validator_ok || !on_unknown_ok {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("règle d'extension interdite par le profil du slot"),
            });
        }
    }
    Ok(())
}

fn verify_bind_versions_live_tx(
    conn: &Connection,
    prepared: &PreparedBindPlan,
) -> Result<(), StoreError> {
    for ver in std::iter::once(&prepared.role)
        .chain(std::iter::once(&prepared.entry_skill))
        .chain(&prepared.skills)
        .chain(&prepared.contracts)
    {
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT publication_state, content_hash
                   FROM registry_versions
                  WHERE registry_version_id = ?1",
                [&ver.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((state, hash)) = row else {
            return Err(StoreError::EvidenceUnavailable(String::from(
                "version référencée par le binding introuvable",
            )));
        };
        if state == "revoked" {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::DefinitionRevoked,
                message: String::from("version de registre révoquée"),
            });
        }
        if state != "published" || hash != ver.content_hash.as_prefixed_str() {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::IncompatibleRole),
                message: String::from("version de registre modifiée ou non publiée"),
            });
        }
    }
    Ok(())
}

type BindDiscoveryReceiptRow = (
    String,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<String>,
);

#[expect(
    clippy::too_many_arguments,
    reason = "Validation complète discovery_receipt_id avant engagement de BindRole"
)]
fn verify_bind_discovery_receipt_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    daemon: &DaemonGuardContext,
    now: TimestampMs,
    command_id: CommandId,
    disc_id: &str,
    project_id: ProjectId,
    role_ref: &BindVersionRef,
    role_ver: &BindRegistryVersion,
    slot_id: &str,
) -> Result<(), StoreError> {
    let trimmed = disc_id.trim();
    if trimmed.is_empty() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("discovery_receipt_id invalide"),
        });
    }
    let row: Option<BindDiscoveryReceiptRow> = conn
        .query_row(
            "SELECT r.authority_generation, r.decision, r.content_hash,
                    d.project_id, d.valid_until_ms, q.project_id
               FROM discovery_receipts r
               LEFT JOIN discovery_receipt_details d
                 ON d.discovery_receipt_id = r.discovery_receipt_id
               LEFT JOIN discovery_queries q
                 ON q.query_id = d.query_id
              WHERE r.discovery_receipt_id = ?1",
            [trimmed],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((gen_str, decision, hash_str, detail_proj, valid_until, query_proj)) = row else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("reçu de découverte F009 absent pour BindRole"),
        });
    };
    let rec_gen: AuthorityGeneration = gen_str.parse()?;
    if rec_gen != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: rec_gen,
            command_id: Some(command_id),
        });
    }
    if !matches!(decision.as_str(), "create" | "proceed" | "reuse") {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("décision de découverte non favorable pour BindRole"),
        });
    }
    let (Some(d_proj), Some(until)) = (detail_proj, valid_until) else {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("détails du reçu de découverte incomplets"),
        });
    };
    let parsed_proj: ProjectId = d_proj.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from(
            "discovery_receipt_details.project_id invalide",
        ))
    })?;
    if parsed_proj != project_id || until < now.as_i64() {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("reçu de découverte expiré ou hors projet"),
        });
    }
    if let Some(qp_raw) = query_proj {
        let qp: ProjectId = qp_raw.parse().map_err(|_| {
            StoreError::StorageCorrupt(String::from("discovery_queries.project_id invalide"))
        })?;
        if qp != project_id {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from("requête de découverte F009 hors projet cible"),
            });
        }
    }
    if role_ver.scope.kind == "project"
        && role_ver.scope.owner() != Some(project_id.to_string().as_str())
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("portée du rôle incompatible avec le projet du reçu"),
        });
    }
    let content_hash: Sha256Digest = hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("discovery_receipts.content_hash invalide"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, content_hash)?;
    let doc: Value = serde_json::from_slice(&bytes).map_err(|e| {
        StoreError::StorageCorrupt(format!("contenu JSON du reçu de découverte corrompu : {e}"))
    })?;
    verify_bind_discovery_cas_doc(
        &doc, trimmed, &decision, project_id, role_ref, role_ver, slot_id,
    )?;
    verify_bind_discovery_uses_conn(conn, trimmed, project_id, role_ref, role_ver, slot_id)
}

fn verify_bind_discovery_cas_doc(
    doc: &Value,
    receipt_id: &str,
    decision: &str,
    project_id: ProjectId,
    role_ref: &BindVersionRef,
    role_ver: &BindRegistryVersion,
    slot_id: &str,
) -> Result<(), StoreError> {
    let Some(obj) = doc.as_object() else {
        return Err(StoreError::StorageCorrupt(String::from(
            "document CAS de découverte non objet JSON",
        )));
    };
    let proj_str = project_id.to_string();

    if let Some(cas_rid) = obj.get("receipt_id").and_then(Value::as_str)
        && cas_rid != receipt_id
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("receipt_id du reçu CAS diverge de discovery_receipt_id"),
        });
    }
    if let Some(cas_dec) = obj.get("decision").and_then(Value::as_str)
        && cas_dec != decision
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("décision du reçu CAS diverge de discovery_receipts.decision"),
        });
    }
    if let Some(fresh) = obj.get("freshness").and_then(Value::as_str)
        && fresh != "valid"
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("reçu de découverte F009 non frais (freshness != valid)"),
        });
    }
    let scope_ref = obj
        .get("validation_basis")
        .and_then(|v| v.get("scope_ref"))
        .and_then(Value::as_str)
        .or_else(|| obj.get("project_id").and_then(Value::as_str));
    if let Some(sr) = scope_ref
        && sr != proj_str
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("scope_ref du reçu de découverte diverge du projet cible"),
        });
    }
    if let Some(scope_obj) = obj.get("scope").and_then(Value::as_object) {
        let kind_ok = scope_obj
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|k| k == role_ver.scope.kind);
        let owner_ok = match scope_obj.get("owner_id") {
            Some(Value::String(owner)) => role_ver.scope.owner() == Some(owner.as_str()),
            Some(Value::Null) | None => role_ver.scope.kind == "global",
            _ => false,
        };
        if !kind_ok || !owner_ok {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from("scope du reçu de découverte incompatible avec role_ref"),
            });
        }
    }
    verify_bind_discovery_target_fields(obj, decision, role_ref, role_ver, slot_id)
}

fn verify_bind_discovery_target_fields(
    obj: &serde_json::Map<String, Value>,
    decision: &str,
    role_ref: &BindVersionRef,
    role_ver: &BindRegistryVersion,
    slot_id: &str,
) -> Result<(), StoreError> {
    let scope_owner = role_ver.scope.owner().unwrap_or("global");
    let qualified_role = format!("role:{}:{scope_owner}:{}", role_ver.scope.kind, role_ref.id);
    let matches_role_target =
        |cand: &str| cand == role_ref.id || cand == qualified_role || cand == role_ver.id;

    match obj.get("target_resource_id") {
        Some(Value::String(trid)) if !trid.trim().is_empty() => {
            if !matches_role_target(trid.trim()) {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::DiscoveryRequired),
                    message: String::from(
                        "target_resource_id du reçu de découverte ne correspond pas au rôle ciblé",
                    ),
                });
            }
        }
        Some(Value::Null) | None if decision != "reuse" => {}
        _ => {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from(
                    "reçu de découverte reuse/ciblé sans target_resource_id concordant",
                ),
            });
        }
    }
    if let Some(tvr) = obj.get("target_version_ref")
        && !tvr.is_null()
    {
        let ver_str = role_ref.version.to_string();
        let ver_v = format!("v{ver_str}");
        let ver_at = format!("{}@{ver_str}", role_ref.id);
        let ok = match tvr {
            Value::String(s) => s == &role_ver.id || s == &ver_str || s == &ver_v || s == &ver_at,
            Value::Object(m) => {
                let id_ok = m
                    .get("id")
                    .and_then(Value::as_str)
                    .is_none_or(|id| id == role_ref.id);
                let num_ok = m
                    .get("version")
                    .and_then(Value::as_u64)
                    .is_none_or(|v| v == u64::from(role_ref.version));
                id_ok && num_ok
            }
            _ => false,
        };
        if !ok {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from("target_version_ref du reçu diverge de role_ref"),
            });
        }
    }
    if let Some(cas_slot) = obj.get("slot_id").and_then(Value::as_str)
        && cas_slot != slot_id
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::DiscoveryRequired),
            message: String::from("slot_id du reçu de découverte diverge du slot ciblé"),
        });
    }
    Ok(())
}

fn verify_bind_discovery_uses_conn(
    conn: &Connection,
    receipt_id: &str,
    project_id: ProjectId,
    role_ref: &BindVersionRef,
    role_ver: &BindRegistryVersion,
    slot_id: &str,
) -> Result<(), StoreError> {
    let mut stmt = conn.prepare(
        "SELECT project_id, target_kind, target_id, target_version
           FROM discovery_uses
          WHERE discovery_receipt_id = ?1",
    )?;
    let rows = stmt
        .query_map([receipt_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let proj_str = project_id.to_string();
    let scope_owner = role_ver.scope.owner().unwrap_or("global");
    let qualified_role = format!("role:{}:{scope_owner}:{}", role_ver.scope.kind, role_ref.id);
    let ver_str = role_ref.version.to_string();
    let ver_v = format!("v{ver_str}");
    for (u_proj, target_kind, target_id, target_ver) in rows {
        if u_proj != proj_str {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from("usage discovery_uses hors projet cible"),
            });
        }
        if matches!(target_kind.as_str(), "role" | "registry_role") {
            let id_ok =
                target_id == role_ref.id || target_id == qualified_role || target_id == role_ver.id;
            let ver_ok = target_ver
                .as_deref()
                .is_none_or(|tv| tv == ver_str || tv == ver_v || tv == role_ver.id);
            if !id_ok || !ver_ok {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::DiscoveryRequired),
                    message: String::from(
                        "usage discovery_uses incompatible avec la version de rôle ciblée",
                    ),
                });
            }
        } else if matches!(target_kind.as_str(), "slot" | "workflow_slot") && target_id != slot_id {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::DiscoveryRequired),
                message: String::from("usage discovery_uses lié à un autre slot"),
            });
        }
    }
    Ok(())
}

fn task_nodes_for_slot(definition: &Value, slot_id: &str) -> Vec<String> {
    let mut nodes = Vec::new();
    let Some(body) = definition.get("body") else {
        return nodes;
    };
    let mut pending = vec![body];
    while let Some(node) = pending.pop() {
        if node.get("kind").and_then(Value::as_str) == Some("task")
            && node.get("binding").and_then(Value::as_str) == Some(slot_id)
            && let Some(node_id) = node.get("id").and_then(Value::as_str)
        {
            nodes.push(node_id.to_owned());
        }
        push_bind_children(&mut pending, node);
    }
    nodes
}

fn push_bind_children<'a>(pending: &mut Vec<&'a Value>, node: &'a Value) {
    match node.get("kind").and_then(Value::as_str) {
        Some("sequence" | "parallel" | "try") => {
            if let Some(steps) = node.get("steps").and_then(Value::as_array) {
                pending.extend(steps);
            }
            if let Some(catch) = node.get("catch") {
                pending.push(catch);
            }
            if let Some(finally) = node.get("finally") {
                pending.push(finally);
            }
        }
        Some("branch") => {
            if let Some(branches) = node.get("branches").and_then(Value::as_array) {
                for b in branches {
                    if let Some(body) = b.get("body") {
                        pending.push(body);
                    }
                }
            }
            if let Some(default_body) = node.get("default") {
                pending.push(default_body);
            }
        }
        Some("loop") => {
            if let Some(body) = node.get("body") {
                pending.push(body);
            }
        }
        _ => {}
    }
}
