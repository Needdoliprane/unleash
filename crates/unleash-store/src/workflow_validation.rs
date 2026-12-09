// SPDX-License-Identifier: Apache-2.0
//! Rapports immuables de validation des brouillons et catalogues figés (REQ-COMP-002).

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;
use unleash_domain::{ActorId, ProjectId, Revision, Sha256Digest, TimestampMs};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ReasonCode, ReceiptState, ValidateWorkflowDraftPayload,
    WorkflowValidationProjection, canonicalize_to_vec, compute_command_digest_v2,
    parse_json_value_strict,
    workflow_validation::{
        WorkflowCatalogueSnapshotRef, WorkflowValidationProfile, WorkflowValidationStatus,
    },
};
use uuid::Uuid;

use crate::commands::{
    AggregateKind, CommandMutation, CommitCommandRequest, CommitOutcome, classify_command_replay,
    ensure_creation_rev, read_daemon_state_conn,
};
use crate::objects::{
    PreparedObjectHandle, PublishObjectReferenceRequest, has_owned_preparation_pin,
    object_relative_path, read_object_record_conn, tx_publish_object_reference,
};
use crate::workflow_publication::Manifest;
use crate::{
    SnapshotProjection, StoreConfig, StoreError, UnleashStore, WorkflowValidationRegistryEntry,
    workflow_draft,
};

pub(crate) const COMMAND: &str = "ValidateWorkflowDraft";
pub(crate) const NORMALIZED_FIELD: &str = "normalized_digest";

/// Lie les coordonnées du rapport au reçu avant toute recherche de rejeu.
pub(crate) fn validate_identity(req: &CommitCommandRequest) -> Result<bool, StoreError> {
    let envelope = &req.envelope;
    let report = match &req.mutation {
        CommandMutation::RecordWorkflowValidation { report, .. }
        | CommandMutation::RecordWorkflowValidationWithNormalizedObject { report, .. } => report,
        _ if envelope.command_type == COMMAND => {
            return Err(invalid("Rapport de validation absent de la commande"));
        }
        _ => return Ok(false),
    };
    let result_ref = format!("workflow-validation:{}", report.validation_report_id);
    if envelope.command_type != COMMAND
        || report.validation_report_id.is_nil()
        || envelope.aggregate_id != report.validation_report_id
        || envelope.project_id != Some(report.project_id)
        || req.target_aggregate != AggregateKind::WorkflowValidationReport
        || req.receipt_state != ReceiptState::Completed
        || req.result_ref.as_deref() != Some(result_ref.as_str())
    {
        return Err(invalid("Rapport de validation incohérent avec la commande"));
    }
    Ok(true)
}

/// Vérifie les formes JSON et les coordonnées CAS préparées.
pub(crate) fn verify_prepared(req: &CommitCommandRequest) -> Result<(), StoreError> {
    let (report, catalogue_manifest_jcs, normalized_object) = match &req.mutation {
        CommandMutation::RecordWorkflowValidation {
            report,
            catalogue_manifest_jcs,
        } => (report, catalogue_manifest_jcs, None),
        CommandMutation::RecordWorkflowValidationWithNormalizedObject {
            report,
            catalogue_manifest_jcs,
            normalized_object,
        } => (report, catalogue_manifest_jcs, Some(normalized_object)),
        _ => return Ok(()),
    };
    // La projection publique peut être construite directement par le producteur.
    serde_json::from_value::<WorkflowValidationProjection>(serde_json::to_value(report)?)
        .map_err(|_| invalid("Projection de rapport de validation invalide"))?;
    validate_manifest_jcs(catalogue_manifest_jcs)?;
    if let Some(object) = normalized_object {
        validate_normalized_object(report, object)?;
    }
    Ok(())
}

fn validate_normalized_object(
    report: &WorkflowValidationProjection,
    prepared: &PreparedObjectHandle,
) -> Result<(), StoreError> {
    if report.status != WorkflowValidationStatus::Valid
        || report.normalized_digest != Some(prepared.object_hash)
    {
        return Err(invalid(
            "Empreinte des octets normalisés différente du rapport",
        ));
    }
    let path = object_relative_path(&prepared.object_hash, prepared.object_generation);
    if prepared.relative_path != path {
        return Err(invalid("Chemin incohérent pour l'objet normalisé"));
    }
    Ok(())
}

/// Revalide le brouillon et retient le rapport avec son manifeste dans la transaction du reçu.
pub(crate) fn insert_tx(
    tx: &Transaction<'_>,
    envelope: &CommandEnvelope,
    report: &WorkflowValidationProjection,
    manifest_jcs: &[u8],
) -> Result<Revision, StoreError> {
    ensure_creation_rev(envelope.expected_revision, envelope.command_id)?;
    let payload: ValidateWorkflowDraftPayload =
        serde_json::from_value(Value::Object(envelope.payload.clone()))
            .map_err(|_| invalid("Payload ValidateWorkflowDraft invalide"))?;
    let catalogue = report.catalogue_snapshot_ref;
    if payload.draft_id != report.draft_id
        || payload.draft_revision != report.draft_revision
        || payload
            .catalogue_snapshot_ref
            .is_some_and(|reference| reference != catalogue)
    {
        return Err(invalid("Entrées du rapport incohérentes avec la commande"));
    }

    let draft = workflow_draft::get_conn(tx, report.draft_id, report.project_id, None)?;
    if draft.revision != report.draft_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: draft.revision,
            expected_revision: report.draft_revision,
            command_id: Some(envelope.command_id),
        });
    }
    if draft.text_hash != report.draft_digest {
        return Err(invalid("Empreinte du rapport différente du brouillon"));
    }

    if Sha256Digest::from_bytes(manifest_jcs) != catalogue.digest {
        return Err(invalid("Empreinte du manifeste de catalogue incohérente"));
    }
    let may_retain = payload.catalogue_snapshot_ref.is_none();
    retain_manifest_tx(
        tx,
        report.project_id,
        catalogue.digest,
        manifest_jcs,
        may_retain,
    )?;
    if !may_retain {
        // Une dépendance peut perdre son éligibilité pendant la compilation.
        let profile = report
            .workflow_profile
            .unwrap_or(WorkflowValidationProfile::V1);
        Manifest::decode(manifest_jcs, profile)?.require_eligible(tx, report.project_id)?;
    }

    let inserted = tx.execute(
        "INSERT INTO workflow_validation_reports
            (validation_report_id, project_id, catalogue_digest, report_json)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(validation_report_id) DO NOTHING",
        params![
            report.validation_report_id.to_string(),
            report.project_id.to_string(),
            catalogue.digest.to_string(),
            serde_json::to_string(report)?,
        ],
    )?;
    if inserted == 0 {
        return Err(StoreError::RevisionConflict {
            current_revision: Revision::new(1),
            expected_revision: envelope.expected_revision,
            command_id: Some(envelope.command_id),
        });
    }
    Ok(Revision::new(1))
}

/// Ajoute la référence CAS du rapport et libère son pin dans la transaction du reçu.
pub(crate) fn insert_with_normalized_object_tx(
    tx: &Transaction<'_>,
    (config, now): (&StoreConfig, TimestampMs),
    envelope: &CommandEnvelope,
    report: &WorkflowValidationProjection,
    manifest_jcs: &[u8],
    prepared: &PreparedObjectHandle,
) -> Result<Revision, StoreError> {
    validate_normalized_object(report, prepared)?;
    let revision = insert_tx(tx, envelope, report, manifest_jcs)?;
    let reference = PublishObjectReferenceRequest {
        pin_id: prepared.pin_id.clone(),
        object_hash: prepared.object_hash,
        object_generation: prepared.object_generation,
        owner_kind: AggregateKind::WorkflowValidationReport.as_str().to_owned(),
        owner_id: report.validation_report_id.to_string(),
        source_field: NORMALIZED_FIELD.to_owned(),
    };
    if !has_owned_preparation_pin(tx, &reference, envelope.authority_generation)?
        || read_object_record_conn(tx, prepared.object_hash)?.relative_path
            != prepared.relative_path
    {
        return Err(StoreError::EvidenceUnavailable(
            "Objet normalisé sans pin exact du rapport".to_owned(),
        ));
    }
    tx_publish_object_reference(tx, config.id_generator.as_ref(), now, &reference)?;
    Ok(revision)
}

fn validate_manifest_jcs(manifest_jcs: &[u8]) -> Result<(), StoreError> {
    let invalid_manifest = || invalid("Le manifeste de catalogue doit être un objet JSON RFC 8785");
    let json = std::str::from_utf8(manifest_jcs).map_err(|_| invalid_manifest())?;
    let value = parse_json_value_strict(json).map_err(|_| invalid_manifest())?;
    let canonical = canonicalize_to_vec(&value).map_err(|_| invalid_manifest())?;
    if value.as_object().is_none_or(serde_json::Map::is_empty)
        || canonical.as_slice() != manifest_jcs
    {
        return Err(invalid_manifest());
    }
    Ok(())
}

fn retain_manifest_tx(
    tx: &Transaction<'_>,
    project: ProjectId,
    digest: Sha256Digest,
    manifest_jcs: &[u8],
    may_retain: bool,
) -> Result<(), StoreError> {
    // Une référence explicite doit relire un catalogue déjà retenu pour ce projet.
    if may_retain
        && tx.execute(
            "INSERT INTO workflow_validation_catalogues (project_id, catalogue_digest, manifest_jcs)
             VALUES (?1, ?2, ?3) ON CONFLICT(project_id, catalogue_digest) DO NOTHING",
            params![project.to_string(), digest.to_string(), manifest_jcs],
        )? == 1
    {
        return Ok(());
    }
    let retained = read_manifest_conn(tx, project, digest)?;
    if retained.as_slice() != manifest_jcs {
        return Err(StoreError::InvariantViolation(
            "Le manifeste diverge des octets retenus pour cette empreinte".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn read_manifest_conn(
    conn: &Connection,
    project: ProjectId,
    digest: Sha256Digest,
) -> Result<Vec<u8>, StoreError> {
    let manifest: Vec<u8> = conn
        .query_row(
            "SELECT manifest_jcs FROM workflow_validation_catalogues
             WHERE project_id=?1 AND catalogue_digest=?2",
            params![project.to_string(), digest.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound("Catalogue introuvable dans le projet".to_owned()))?;
    if Sha256Digest::from_bytes(&manifest) != digest {
        return Err(StoreError::InvariantViolation(
            "Empreinte du catalogue stocké incohérente".to_owned(),
        ));
    }
    Ok(manifest)
}

pub(crate) fn read_report_conn(
    conn: &Connection,
    report_id: Uuid,
    project: ProjectId,
) -> Result<WorkflowValidationProjection, StoreError> {
    let (report_json, digest): (String, String) = conn
        .query_row(
            "SELECT report_json, catalogue_digest FROM workflow_validation_reports
             WHERE validation_report_id=?1 AND project_id=?2",
            params![report_id.to_string(), project.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound("Rapport introuvable dans le projet".to_owned()))?;
    let report: WorkflowValidationProjection = serde_json::from_str(&report_json)
        .map_err(|_| StoreError::InvariantViolation("Rapport stocké invalide".to_owned()))?;
    if report.validation_report_id != report_id
        || report.project_id != project
        || report.catalogue_snapshot_ref.digest.as_prefixed_str() != digest
    {
        return Err(StoreError::InvariantViolation(
            "Coordonnées du rapport stocké incohérentes".to_owned(),
        ));
    }
    Ok(report)
}

impl UnleashStore {
    /// Recherche le reçu exact d'une validation avant la lecture du brouillon ou du catalogue.
    /// `actor` et `allowed_projects` proviennent de la session autorisée par le daemon.
    /// # Errors
    /// Refuse une identité ou une portée incohérente, une lignée périmée, un autre digest
    /// pour la même clé de commande ou une réponse tombstonée.
    pub fn lookup_workflow_validation_command(
        &self,
        envelope: &CommandEnvelope,
        actor: &ActorId,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<Option<CommandReceipt>, StoreError> {
        let project = envelope
            .project_id
            .ok_or_else(|| invalid("ValidateWorkflowDraft requiert project_id"))?;
        authorize_project(project, allowed_projects)?;
        if envelope.command_type != COMMAND || envelope.aggregate_id.is_nil() {
            return Err(invalid("Identité de commande de validation incohérente"));
        }
        let digest = compute_command_digest_v2(envelope)?;
        self.read_snapshot(|conn, _| {
            let daemon = read_daemon_state_conn(conn)?;
            classify_command_replay(conn, &daemon, actor, envelope, digest)
        })
    }

    /// Retient le rapport valide, les octets CAS préparés et le reçu dans une seule transaction.
    ///
    /// Le producteur prépare le pin pour le type `WorkflowValidationReport` et l'UUID du
    /// rapport. Un nouvel engagement libère le pin dans la transaction. En cas de rejeu ou
    /// d'échec avant commit, le producteur reste responsable du pin préparé.
    ///
    /// # Errors
    /// Refuse des coordonnées, une empreinte ou un pin incohérents, et propage les erreurs de
    /// révision, de stockage et de la transaction de commande.
    pub fn record_workflow_validation_with_normalized_object(
        &self,
        mut request: CommitCommandRequest,
        normalized_object: PreparedObjectHandle,
    ) -> Result<CommitOutcome, StoreError> {
        let CommandMutation::RecordWorkflowValidation {
            report,
            catalogue_manifest_jcs,
        } = request.mutation
        else {
            return Err(invalid("La demande doit porter un rapport de validation"));
        };
        request.mutation = CommandMutation::RecordWorkflowValidationWithNormalizedObject {
            report,
            catalogue_manifest_jcs,
            normalized_object,
        };
        self.commit_command(request)
    }

    /// Relit le rapport immuable d'un projet et son watermark dans la même transaction.
    ///
    /// # Errors
    /// Refuse un projet hors portée, un rapport absent de ce projet ou des données incohérentes.
    pub fn get_workflow_validation_snapshot(
        &self,
        report_id: Uuid,
        project: ProjectId,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<SnapshotProjection<WorkflowValidationProjection>, StoreError> {
        authorize_project(project, allowed_projects)?;
        self.project_snapshot(|conn| read_report_conn(conn, report_id, project))
    }

    /// Relit et vérifie les octets RFC 8785 d'un catalogue retenu pour le projet.
    ///
    /// # Errors
    /// Refuse un projet hors portée, une référence inconnue ou une empreinte incohérente.
    pub fn read_workflow_validation_catalogue_manifest(
        &self,
        project: ProjectId,
        catalogue: WorkflowCatalogueSnapshotRef,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<Vec<u8>, StoreError> {
        authorize_catalogue(project, catalogue, allowed_projects)?;
        self.read_snapshot(|conn, _| read_manifest_conn(conn, project, catalogue.digest))
    }

    /// Résout les seules versions éligibles d'un catalogue v1 retenu pour la compilation.
    /// Retourne le manifeste exact et ses entrées dans un même snapshot.
    /// # Errors
    /// Refuse une référence hors portée, un manifeste invalide ou une dépendance indisponible.
    pub fn resolve_workflow_validation_catalogue(
        &self,
        project: ProjectId,
        catalogue: WorkflowCatalogueSnapshotRef,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<(Vec<u8>, Vec<WorkflowValidationRegistryEntry>), StoreError> {
        authorize_catalogue(project, catalogue, allowed_projects)?;
        self.read_snapshot(|conn, _| {
            let manifest = read_manifest_conn(conn, project, catalogue.digest)?;
            let entries = Manifest::decode(&manifest, WorkflowValidationProfile::V1)?
                .eligible_registry_entries(conn, project)?;
            Ok((manifest, entries))
        })
    }
}

fn authorize_catalogue(
    project: ProjectId,
    catalogue: WorkflowCatalogueSnapshotRef,
    allowed_projects: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    authorize_project(project, allowed_projects)?;
    if catalogue.schema_version != 1 {
        return Err(invalid("Version de référence de catalogue inconnue"));
    }
    Ok(())
}

fn authorize_project(
    project: ProjectId,
    allowed_projects: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if allowed_projects.is_some_and(|allowed| !allowed.contains(&project)) {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: "Projet hors du périmètre de lecture des rapports".to_owned(),
        });
    }
    Ok(())
}

fn invalid(message: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: message.to_owned(),
    }
}
