// SPDX-License-Identifier: Apache-2.0
//! Publie les octets normalisés d'un rapport exact dans la transaction du reçu.

mod catalogue;
mod history;

use std::collections::HashSet;

use rusqlite::{Connection, Transaction, params};
use unleash_domain::{ProjectId, Revision, TimestampMs};
use unleash_protocol::{
    CommandEnvelope, EventCausationKind, PublishWorkflowVersionPayload, ReasonCode, ReceiptState,
    Sensitivity, WorkflowValidationProjection, compute_command_digest_v2,
    workflow_validation::WorkflowValidationStatus,
};
use uuid::Uuid;

use crate::commands::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome, DaemonStateRow,
    EventAppendSpec, classify_command_replay, read_daemon_state_conn,
};
use crate::objects::{read_object_record_conn, read_verified_object_bytes_conn};
use crate::policies_secrets::require_human_decider;
use crate::workflow_run_plan::require_reference;
use crate::{CallerAuthority, StoreConfig, StoreError, UnleashStore, workflow_draft};

pub(crate) const COMMAND: &str = "PublishWorkflowVersion";
const VERSION_OWNER: &str = "workflow_version";
const VERSION_FIELD: &str = "content_hash";

/// Vérifications préparées d'une publication, produites par le Store.
#[derive(Debug, Clone)]
pub struct PreparedWorkflowPublication {
    project: ProjectId,
    payload: PublishWorkflowVersionPayload,
    version: u32,
    key: Uuid,
    report: WorkflowValidationProjection,
    object_generation: i64,
    dependencies: Vec<catalogue::PinnedDependency>,
    history: history::LegacyHistory,
}

impl PreparedWorkflowPublication {
    fn result_ref(&self) -> String {
        format!("workflow-version:{}", self.key)
    }

    fn version_event(&self, envelope: &CommandEnvelope) -> EventAppendSpec {
        EventAppendSpec {
            event_type: "WorkflowVersionPublished".to_owned(),
            aggregate_type: AggregateKind::WorkflowVersion,
            aggregate_id: self.key,
            aggregate_revision: Revision::new(1),
            project_id: Some(self.project),
            correlation_id: envelope.command_id.as_uuid(),
            causation_kind: EventCausationKind::Command,
            causation_id: None,
            payload: serde_json::Map::from_iter([
                ("workflow_id".to_owned(), self.payload.workflow_id().into()),
                ("version".to_owned(), self.version.into()),
                (
                    "normalized_digest".to_owned(),
                    self.payload.normalized_digest().to_string().into(),
                ),
                (
                    "validation_report_id".to_owned(),
                    self.payload.validation_report_id().to_string().into(),
                ),
            ]),
            sensitivity: Sensitivity::Project,
            outbox_destinations: Vec::new(),
        }
    }
}

impl UnleashStore {
    /// Publie une définition validée, puis rend le reçu exact de toute répétition.
    ///
    /// Le demandeur et le périmètre projet viennent de la session authentifiée. Les
    /// fichiers CAS sont vérifiés en préparation. Le writer relit leurs références
    /// vivantes et engage la version, sa référence, l'événement et le reçu ensemble.
    ///
    /// # Errors
    /// Refuse un projet, un rapport, un objet ou une dépendance inéligible et les
    /// conflits de version ou d'idempotence.
    pub fn publish_workflow_version(
        &self,
        envelope: CommandEnvelope,
        caller: CallerAuthority,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<CommitOutcome, StoreError> {
        require_human_decider(&caller, COMMAND)?;
        let project = envelope
            .project_id
            .ok_or_else(|| invalid("La publication requiert project_id"))?;
        workflow_draft::require_project_access(project, allowed_projects, COMMAND)?;
        if envelope
            .actor_ref
            .as_deref()
            .is_some_and(|actor| actor != caller.actor_id.as_str())
        {
            return Err(invalid("Acteur de publication incohérent"));
        }
        let payload = decode(&envelope)?;
        let digest = compute_command_digest_v2(&envelope)?;
        let replay = || {
            self.read_snapshot(|conn, _| {
                let daemon = read_daemon_state_conn(conn)?;
                classify_command_replay(conn, &daemon, &caller.actor_id, &envelope, digest)
            })
            .map(|receipt| receipt.map(CommitOutcome::IdempotentReplay))
        };
        if let Some(outcome) = replay()? {
            return Ok(outcome);
        }
        let prepared =
            self.read_snapshot(|conn, _| prepare(conn, self.config(), &envelope, project, payload));
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return replay()?.ok_or(error),
        };
        self.commit_command(CommitCommandRequest {
            actor_id: caller.actor_id,
            envelope,
            target_aggregate: AggregateKind::WorkflowDraft,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(prepared.result_ref()),
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::PublishWorkflowVersion(Box::new(prepared)),
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
    }
}

pub(crate) fn validate_identity(request: &CommitCommandRequest) -> Result<(), StoreError> {
    let envelope = &request.envelope;
    let CommandMutation::PublishWorkflowVersion(prepared) = &request.mutation else {
        if envelope.command_type == COMMAND {
            return Err(invalid("La publication requiert une préparation du Store"));
        }
        return Ok(());
    };
    if decode(envelope)? != prepared.payload
        || envelope.project_id != Some(prepared.project)
        || envelope
            .actor_ref
            .as_deref()
            .is_some_and(|actor| actor != request.actor_id.as_str())
        || request.target_aggregate != AggregateKind::WorkflowDraft
        || request.receipt_state != ReceiptState::Completed
        || request.result_ref.as_deref() != Some(prepared.result_ref().as_str())
        || request.operation_id.is_some()
        || request.retention_days_override.is_some()
        || request.fence_assertion.is_some()
        || !request.events.is_empty()
        || !request.capacity_reservations.is_empty()
        || !request.budget_reservations.is_empty()
    {
        return Err(invalid(
            "Préparation de publication incohérente avec la commande",
        ));
    }
    Ok(())
}

fn decode(envelope: &CommandEnvelope) -> Result<PublishWorkflowVersionPayload, StoreError> {
    let payload: PublishWorkflowVersionPayload =
        serde_json::from_value(serde_json::Value::Object(envelope.payload.clone()))
            .map_err(|_| invalid("Payload PublishWorkflowVersion invalide"))?;
    if envelope.command_type != COMMAND
        || envelope.aggregate_id.is_nil()
        || payload.draft_id().as_uuid() != envelope.aggregate_id
        || payload.draft_revision() != envelope.expected_revision
        || payload.validation_report_id().is_nil()
    {
        return Err(invalid(
            "Coordonnées de publication incohérentes avec la commande",
        ));
    }
    Ok(payload)
}

fn prepare(
    conn: &Connection,
    config: &StoreConfig,
    envelope: &CommandEnvelope,
    project: ProjectId,
    payload: PublishWorkflowVersionPayload,
) -> Result<PreparedWorkflowPublication, StoreError> {
    require_schema(read_daemon_state_conn(conn)?.schema_version)?;
    let version = payload
        .expected_previous_version()
        .checked_add(1)
        .ok_or_else(|| invalid("Le prochain numéro dépasse la borne de CreateRun"))?;
    let report = verify_report(conn, envelope, project, &payload)?;
    let history = history::LegacyHistory::read(conn, config, project, payload.workflow_id())?;
    history.require_previous_version(conn, project, &payload)?;

    let normalized_digest = payload.normalized_digest();
    let object_generation = read_object_record_conn(conn, normalized_digest)?.object_generation;
    let bytes = read_verified_object_bytes_conn(conn, config, normalized_digest)?;
    let profile = report
        .workflow_profile
        .ok_or_else(|| invalid("Profil absent du rapport valide"))?;
    let manifest = crate::workflow_validation::read_manifest_conn(
        conn,
        project,
        report.catalogue_snapshot_ref.digest,
    )?;
    let dependencies = catalogue::verify(
        (conn, config),
        project,
        &payload,
        (version, profile),
        (&bytes, &manifest),
    )?;
    Ok(PreparedWorkflowPublication {
        project,
        payload,
        version,
        key: config.id_generator.new_uuid(),
        report,
        object_generation,
        dependencies,
        history,
    })
}

fn verify_report(
    conn: &Connection,
    envelope: &CommandEnvelope,
    project: ProjectId,
    payload: &PublishWorkflowVersionPayload,
) -> Result<WorkflowValidationProjection, StoreError> {
    let report = crate::workflow_validation::read_report_conn(
        conn,
        payload.validation_report_id(),
        project,
    )?;
    let draft = workflow_draft::get_conn(conn, payload.draft_id(), project, None)?;
    if draft.revision != payload.draft_revision() {
        return Err(StoreError::RevisionConflict {
            current_revision: draft.revision,
            expected_revision: payload.draft_revision(),
            command_id: Some(envelope.command_id),
        });
    }
    if report.status != WorkflowValidationStatus::Valid
        || report.draft_id != draft.draft_id
        || report.draft_revision != draft.revision
        || report.draft_digest != draft.text_hash
        || report.normalized_digest != Some(payload.normalized_digest())
    {
        return Err(invalid(
            "Le rapport ne valide pas ce brouillon et ces octets",
        ));
    }
    require_reference(
        conn,
        AggregateKind::WorkflowValidationReport.as_str(),
        &report.validation_report_id.to_string(),
        crate::workflow_validation::NORMALIZED_FIELD,
        payload.normalized_digest(),
    )?;
    Ok(report)
}

pub(crate) fn commit_tx(
    tx: &Transaction<'_>,
    (config, daemon, now): (&StoreConfig, &DaemonStateRow, TimestampMs),
    envelope: &CommandEnvelope,
    publication: &PreparedWorkflowPublication,
    events: &mut Vec<EventAppendSpec>,
) -> Result<Revision, StoreError> {
    require_schema(daemon.schema_version)?;
    let PreparedWorkflowPublication {
        project,
        payload,
        version,
        key,
        report,
        object_generation,
        dependencies,
        history,
    } = publication;
    if verify_report(tx, envelope, *project, payload)? != *report
        || read_object_record_conn(tx, payload.normalized_digest())?.object_generation
            != *object_generation
    {
        return Err(StoreError::EvidenceUnavailable(
            "Rapport ou incarnation CAS de publication modifié".to_owned(),
        ));
    }
    history.require_unchanged(tx)?;
    history.require_previous_version(tx, *project, payload)?;
    for dependency in dependencies {
        dependency.require_eligible(tx, *project)?;
    }

    let key = key.to_string();
    let digest = payload.normalized_digest().to_string();
    tx.execute(
        "INSERT INTO workflow_versions
         (workflow_version_id,registry_version_id,schema_version,visibility,
          content_hash,created_at_ms,publication_project_id)
         VALUES (?1,NULL,1,'published',?2,?3,?4)",
        params![key, digest, now.as_i64(), project.to_string()],
    )?;
    tx.execute(
        "INSERT INTO workflow_publication_versions
         (workflow_version_id,workflow_id,version,validation_report_id)
         VALUES (?1,?2,?3,?4)",
        params![
            key,
            payload.workflow_id(),
            version,
            report.validation_report_id.to_string()
        ],
    )?;
    tx.execute(
        "INSERT INTO object_references
         (reference_id,object_hash,owner_kind,owner_id,source_field,state)
         VALUES (?1,?2,?3,?4,?5,'live')",
        params![
            config.id_generator.new_uuid().to_string(),
            digest,
            VERSION_OWNER,
            key,
            VERSION_FIELD
        ],
    )?;
    events.push(publication.version_event(envelope));
    Ok(payload.draft_revision())
}

fn require_schema(schema_version: i64) -> Result<(), StoreError> {
    if schema_version < crate::migrations::WORKFLOW_PUBLICATION_SCHEMA_VERSION {
        return Err(StoreError::EvidenceUnavailable(
            "La publication de workflow requiert le registre V028".to_owned(),
        ));
    }
    Ok(())
}

fn invalid(message: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: message.to_owned(),
    }
}

fn publication_conflict(message: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: Some(ReasonCode::PublicationConflict),
        message: message.to_owned(),
    }
}
