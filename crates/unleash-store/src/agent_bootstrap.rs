// SPDX-License-Identifier: Apache-2.0
//! Création explicite du premier responsable stratégique d'un projet.

use super::{resolve_delegation_caller_tx, resolve_delegation_role_binding_tx};
use crate::workflow_run_plan::{Role, WorkflowLevel};
use crate::{
    CommitOutcome, StoreError, UnleashStore,
    commands::{
        NewAgent, ensure_scope_not_frozen_tx, insert_agent_and_session, read_daemon_state_tx,
    },
    config::{StoreConfig, WriteCriticality},
    conversations::{TxCommandMeta, check_command_replay_tx, commit_event_and_receipt_tx},
    objects::read_verified_object_bytes_conn,
    policies_secrets::{CallerAuthority, CallerRole, SubjectKind, ensure_subject_not_blocked_tx},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use unleash_domain::{AgentId, AgentLevel, AgentState, DaemonMode, ProjectId, Revision};
use unleash_protocol::{
    CommandEnvelope, ReasonCode, ReceiptState, Sensitivity, compute_command_digest_v2,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BootstrapPayload {
    #[serde(rename = "mode")]
    _mode: BootstrapMode,
    #[serde(rename = "level")]
    _level: BootstrapLevel,
    role_binding_ref: String,
    objective: String,
}

#[derive(Deserialize)]
enum BootstrapMode {
    #[serde(rename = "bootstrap_project_leader")]
    ProjectLeader,
}

#[derive(Deserialize)]
enum BootstrapLevel {
    #[serde(rename = "N+2")]
    Strategic,
}

/// Coordonnées attestées de la racine à valider par le harness.
pub struct ProjectLeaderBootstrapSnapshot {
    /// Identité choisie par la commande de création.
    pub agent_id: AgentId,
    /// Projet actif dont l'opérateur a l'accès.
    pub project_id: ProjectId,
}

impl UnleashStore {
    /// Crée une racine N+2 dormante sur choix explicite d'un opérateur humain.
    ///
    /// Cette opération ne matérialise ni mission, ni invocation, ni réservation
    /// de capacité. Le rôle exact reste retenu par une référence d'objet.
    ///
    /// # Errors
    /// Refuse toute autre autorité, un rôle non publié/étranger, une version
    /// incompatible, une identité déjà créée ou une révision non nulle.
    #[expect(
        clippy::too_many_lines,
        reason = "Atomic human-authorized root creation, role retention and durable receipt"
    )]
    pub fn bootstrap_project_leader<F>(
        &self,
        mut envelope: CommandEnvelope,
        caller: CallerAuthority,
        validate: F,
    ) -> Result<CommitOutcome, StoreError>
    where
        F: FnOnce(&ProjectLeaderBootstrapSnapshot) -> Result<(), StoreError> + Send + 'static,
    {
        let payload: BootstrapPayload =
            serde_json::from_value(Value::Object(envelope.payload.clone())).map_err(|error| {
                StoreError::InvalidArgument {
                    reason: None,
                    message: format!("Bootstrap CreateAgent invalide : {error}"),
                }
            })?;
        if envelope.command_type != "CreateAgent"
            || envelope.aggregate_id.is_nil()
            || envelope.project_id.is_none()
            || payload.objective.trim().is_empty()
            || payload.objective.len() > 8192
            || payload.role_binding_ref.trim().is_empty()
        {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "Bootstrap exige projet, nouvel agent, rôle exact et objectif borné"
                    .into(),
            });
        }
        if caller.role != CallerRole::HumanOperator {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::OperationNotAuthorized,
                message: "Seul un opérateur humain peut initialiser un responsable stratégique"
                    .into(),
            });
        }
        envelope
            .actor_ref
            .get_or_insert_with(|| caller.actor_id.to_string());
        let digest = compute_command_digest_v2(&envelope)?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            if let Some(receipt) = check_command_replay_tx(
                tx, &caller.actor_id, envelope.command_id, envelope.authority_generation, digest,
            )? {
                return Ok(CommitOutcome::IdempotentReplay(receipt));
            }
            let daemon = read_daemon_state_tx(tx)?;
            if daemon.mode != DaemonMode::Ready {
                return Err(StoreError::RecoveryInProgress("Bootstrap requires a ready daemon".into()));
            }
            if daemon.authority_generation != envelope.authority_generation {
                return Err(StoreError::StaleAuthorityGeneration {
                    expected: daemon.authority_generation,
                    actual: envelope.authority_generation,
                    command_id: Some(envelope.command_id),
                });
            }
            let project_id = envelope.project_id.ok_or_else(|| {
                StoreError::InvalidArgument { reason: None, message: "Projet requis".into() }
            })?;
            let active: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id=?1 AND state='active')",
                [project_id.to_string()], |row| row.get(0),
            )?;
            if !active {
                return Err(StoreError::NotFound("Projet actif introuvable".into()));
            }
            let agent_id = AgentId::from_uuid(envelope.aggregate_id);
            let existing: Option<i64> = tx.query_row(
                "SELECT revision FROM agents WHERE agent_id=?1",
                [agent_id.to_string()], |row| row.get(0),
            ).optional()?;
            if existing.is_some() || envelope.expected_revision != Revision::INITIAL {
                let current = existing.map(u64::try_from).transpose()
                    .map_err(|_| StoreError::StorageCorrupt("Révision agent négative".into()))?
                    .unwrap_or(0);
                return Err(StoreError::RevisionConflict {
                    current_revision: Revision::new(current),
                    expected_revision: envelope.expected_revision,
                    command_id: Some(envelope.command_id),
                });
            }
            let (principal, caller_agent) = resolve_delegation_caller_tx(tx, &caller)?;
            if caller_agent.is_some() {
                return Err(StoreError::CapabilityDenied {
                    reason: ReasonCode::OperationNotAuthorized,
                    message: "Une identité agente ne peut initialiser sa propre autorité".into(),
                });
            }
            ensure_subject_not_blocked_tx(
                tx, SubjectKind::Actor, caller.actor_id.as_str(), Some(project_id),
            )?;
            ensure_scope_not_frozen_tx(tx, Some(project_id), None, None)?;
            let role = resolve_delegation_role_binding_tx(tx, project_id, &payload.role_binding_ref)?;
            validate_role_document_level(tx, &config, &role, project_id, "N+2")?;
            validate(&ProjectLeaderBootstrapSnapshot { agent_id, project_id })?;
            let session_id = insert_agent_and_session(tx, &config, now, &NewAgent {
                agent_id,
                level: AgentLevel::NPlus2,
                organization_parent_id: None,
                created_by_agent_id: None,
                project_id: Some(project_id),
                state: AgentState::Dormant,
            })?;
            let agent_principal = format!("agent:{agent_id}");
            tx.execute(
                "INSERT INTO principals(principal_id,principal_kind,actor_id,state,created_at_ms)
                 VALUES(?1,'agent',?1,'active',?2)",
                params![agent_principal, now.as_i64()],
            )?;
            tx.execute(
                "INSERT INTO object_references(reference_id,object_hash,owner_kind,owner_id,source_field,state)
                 SELECT ?1,content_hash,'agent',?2,'bootstrap_role','live'
                   FROM registry_versions WHERE registry_version_id=?3",
                params![config.id_generator.new_uuid().to_string(),agent_id.to_string(),role],
            )?;
            let committed = commit_event_and_receipt_tx(tx, &config, now, digest, TxCommandMeta {
                actor_id: &caller.actor_id,
                command_id: envelope.command_id,
                request_id: envelope.request_id,
                authority_generation: envelope.authority_generation,
                command_type: "CreateAgent",
                aggregate_type: "agent",
                aggregate_id: agent_id.as_uuid(),
                project_id: Some(project_id),
                new_revision: Revision::new(1),
                event_type: "AgentCreated",
                event_payload: json!({
                    "mode":"bootstrap_project_leader",
                    "agent_id":agent_id,"session_id":session_id,"level":"N+2",
                    "organization_parent_id":null,"created_by_agent_id":null,
                    "role_binding_ref":role,"objective":payload.objective,
                    "authorized_by_principal_id":principal,"state":"dormant",
                }),
                sensitivity: Sensitivity::Project,
                receipt_state: ReceiptState::Completed,
                result_ref: Some(format!("agent:{agent_id}")),
            })?;
            Ok(CommitOutcome::Committed(committed.receipt))
        })
    }
}

pub(super) fn validate_role_document_level(
    conn: &Connection,
    config: &StoreConfig,
    role: &str,
    project_id: ProjectId,
    requested_level: &str,
) -> Result<(), StoreError> {
    let (entry_id, version, scope_kind, owner, hash): (String, i64, String, String, String) = conn
        .query_row(
            "SELECT entry_id,version,scope_kind,scope_owner_key,content_hash
               FROM registry_versions WHERE registry_version_id=?1",
            [role],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
    let bytes = read_verified_object_bytes_conn(conn, config, hash.parse()?)?;
    let content = std::str::from_utf8(&bytes)
        .map_err(|_| StoreError::StorageCorrupt("Le rôle retenu doit être UTF-8".into()))?;
    let outer: Value = unleash_protocol::from_json_str_strict(content)?;
    let document: Role =
        if let Some(content) = outer.get("instructions_markdown").and_then(Value::as_str) {
            unleash_protocol::from_json_str_strict(content)?
        } else {
            serde_json::from_value(outer)?
        };
    let expected_owner = if scope_kind == "global" {
        "global"
    } else {
        owner.as_str()
    };
    let observed_owner = document
        .scope
        .owner_id
        .as_deref()
        .or_else(|| (document.scope.kind == "global").then_some("global"));
    if document.schema_version != "unleash.role.v1"
        || document.id != entry_id
        || i64::from(document.version) != version
        || document.scope.kind != scope_kind
        || observed_owner != Some(expected_owner)
        || (scope_kind == "project" && owner != project_id.to_string())
        || (scope_kind == "global" && owner != "global")
        || document.level
            != Some(match requested_level {
                "N" => WorkflowLevel::N,
                "N+1" => WorkflowLevel::NPlusOne,
                "N+2" => WorkflowLevel::NPlusTwo,
                _ => {
                    return Err(StoreError::InvalidArgument {
                        reason: None,
                        message: "Niveau agent inconnu".into(),
                    });
                }
            })
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: "Le rôle exact publié doit déclarer le niveau demandé et sa portée retenue"
                .into(),
        });
    }
    Ok(())
}
