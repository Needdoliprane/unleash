// SPDX-License-Identifier: Apache-2.0
//! Persistance F016 des rapports scellés, exports d'artefacts, synthèse d'activité,
//! lecture typée des preuves et recherche d'événements.
//!
//! Couvre les 9 opérations : `CreateReportSnapshot`, `ExportReport`, `ExportBundle`,
//! `GetReportSnapshot`, `ListReports`, `CompareReports`, `GetActivitySnapshot`,
//! `ReadEvidence` et `SearchEvents`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActorId, AuthorityGeneration, CommandId, ProjectId, ReceiptId, RequestId, Revision,
    RunId, Sequence, Sha256Digest, StreamId, TimestampMs,
};
use unleash_protocol::{CommandReceipt, ReasonCode, ReceiptState, Sensitivity, canonical_sha256};
use uuid::Uuid;

use crate::commands::read_daemon_state_conn;
use crate::config::{StoreConfig, WriteCriticality};
use crate::conversations::{
    StagedCasObject, TxCommandMeta, bounded_limit, check_command_replay_conn,
    check_command_replay_tx, commit_event_and_receipt_tx, compute_next_offset,
    compute_request_command_digest, escape_like, parse_prefixed_uuid, parse_uuid,
    publish_staged_cas_tx, release_staged_pin, require_active_principal_tx, stage_cas_bytes,
};
use crate::objects::read_verified_object_bytes_conn;
use crate::{SnapshotProjection, StoreError, UnleashStore};

const DEFAULT_PAGE_LIMIT: u32 = 50;
const MAX_PAGE_LIMIT: u32 = 200;

/// Frontière transactionnelle unique admise en V1 pour `CreateReportSnapshot`.
pub const REPORT_BOUNDARY_CURRENT_SNAPSHOT: &str = "current_transactional_snapshot";

/// Destination publique unique admise pour les commandes d'export (jamais un chemin arbitraire).
pub const EXPORT_DESTINATION_CLIENT_STREAM: &str = "client_stream";

/// Format d'un rapport scellé (`report_snapshots.format`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportFormat {
    /// Document JSON structuré.
    Json,
    /// Document Markdown déterministe.
    Markdown,
    /// Document HTML autonome.
    Html,
}

impl ReportFormat {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Markdown => "markdown",
            Self::Html => "html",
        }
    }

    /// Type média HTTP/CAS correspondant.
    #[must_use]
    pub const fn media_type(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::Markdown => "text/markdown",
            Self::Html => "text/html",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "json" => Ok(Self::Json),
            "markdown" => Ok(Self::Markdown),
            "html" => Ok(Self::Html),
            other => Err(StoreError::InvariantViolation(format!(
                "format de rapport inconnu : '{other}'"
            ))),
        }
    }
}

/// Catégorie stricte d'une preuve (`evidence.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    /// Observation produite par un principal fiable (`service`/`system`).
    Observation,
    /// Déclaration émise par un worker (ne vaut jamais preuve d'effet).
    Claim,
    /// Jugement contractuel attribué.
    Judgment,
}

impl EvidenceKind {
    /// Représentation SQL canonique.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observation => "observation",
            Self::Claim => "claim",
            Self::Judgment => "judgment",
        }
    }

    fn parse(raw: &str) -> Result<Self, StoreError> {
        match raw {
            "observation" => Ok(Self::Observation),
            "claim" => Ok(Self::Claim),
            "judgment" => Ok(Self::Judgment),
            other => Err(StoreError::InvariantViolation(format!(
                "evidence.kind inconnu : '{other}'"
            ))),
        }
    }
}

/// Source absente, masquée ou purgée signalée explicitement sans fabrication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingSourceEntry {
    /// Nature de la source manquante (`evidence`, `report_content`, `object`, ...).
    pub kind: String,
    /// Identifiant ou empreinte concernée.
    pub reference: String,
    /// Motif factuel (`purged`, `unavailable`, `missing`).
    pub reason: String,
}

/// Requête de commande `CreateReportSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateReportSnapshotRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Nature du sujet du rapport (`mission`, `run`, `goal`, `project`, ...).
    pub subject_kind: String,
    /// Identifiant du sujet du rapport.
    pub subject_id: String,
    /// Frontière demandée (en V1, uniquement `"current_transactional_snapshot"`).
    pub boundary: String,
    /// Sections à inclure (`outcome`, `deliverables`, `evidence`, `discovery`, `uncertainties`).
    pub sections: Vec<String>,
    /// Format de rendu (`json`, `markdown`, `html`).
    pub format: ReportFormat,
    /// Principal actif créateur du rapport.
    pub created_by_principal_id: String,
}

/// Métadonnées scellées d'un rapport (`report_snapshots`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportSnapshotRecord {
    /// Identifiant unique du rapport.
    pub report_id: Uuid,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Nature du sujet.
    pub subject_kind: String,
    /// Identifiant du sujet.
    pub subject_id: String,
    /// Version de schéma du rapport (`>= 1`).
    pub schema_version: u32,
    /// Frontière transactionnelle (`current_transactional_snapshot`).
    pub boundary: String,
    /// Identifiant du flux au moment de la capture.
    pub as_of_stream_id: StreamId,
    /// Séquence exacte au moment de la capture.
    pub as_of_sequence: Sequence,
    /// Révision de politique d'accès observée.
    pub access_policy_revision: Revision,
    /// Format du rapport scellé.
    pub format: ReportFormat,
    /// Sections capturées.
    pub sections: Vec<String>,
    /// Sources absentes ou purgées constatées à la capture.
    pub missing_sources: Vec<MissingSourceEntry>,
    /// Empreinte `SHA-256` du document stocké en CAS `object_records`.
    pub content_hash: Sha256Digest,
    /// Principal créateur.
    pub created_by_principal_id: String,
    /// Reçu de commande causal.
    pub command_receipt_id: ReceiptId,
    /// Horodatage de création (ms UTC).
    pub created_at_ms: TimestampMs,
    /// Identifiant UUID optionnel du workspace métier/données (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_id: Option<String>,
}

/// Résultat durable de `CreateReportSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportSnapshotResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Enregistrement scellé persisté.
    pub report: ReportSnapshotRecord,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Détail complet d'un rapport relu par `GetReportSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportSnapshotDetail {
    /// Métadonnées scellées.
    pub report: ReportSnapshotRecord,
    /// Vrai si les octets CAS sont toujours disponibles (`live`).
    pub content_available: bool,
    /// Contenu UTF-8 du rapport lorsqu'il est disponible.
    pub content_utf8: Option<String>,
    /// Sources manquantes cumulées (capture + éventuelle purge ultérieure).
    pub missing_sources: Vec<MissingSourceEntry>,
}

/// Requête de commande `ExportReport`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportReportRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Rapport scellé à exporter.
    pub report_id: Uuid,
    /// Format d'export demandé.
    pub format: ReportFormat,
    /// Destination d'export (uniquement `"client_stream"`).
    pub destination_kind: String,
}

/// Cible exacte d'un export de bundle (`ExportBundle`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ExportBundleTarget {
    /// Version exacte du registre (`registry_versions.registry_version_id`).
    RegistryVersion(String),
    /// Version exacte de workflow (`workflow_versions.workflow_version_id`).
    WorkflowVersion(String),
}

/// Requête de commande `ExportBundle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportBundleRequest {
    /// Acteur authentifié émetteur de la commande.
    pub actor_id: ActorId,
    /// Identifiant d'idempotence de commande.
    pub command_id: CommandId,
    /// Identifiant de corrélation de requête.
    pub request_id: RequestId,
    /// Lignée d'autorité active attendue.
    pub authority_generation: AuthorityGeneration,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Version exacte à exporter (sans aucun secret embarqué).
    pub target: ExportBundleTarget,
    /// Destination d'export (uniquement `"client_stream"`).
    pub destination_kind: String,
}

/// Entrée du manifeste d'un export préparé.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportManifestFile {
    /// Chemin logique dans l'archive/flux d'export.
    pub path: String,
    /// Type média.
    pub media_type: String,
    /// Taille en octets.
    pub byte_length: u64,
    /// Empreinte `SHA-256`.
    pub sha256: Sha256Digest,
}

/// Résultat durable d'une commande `ExportReport` ou `ExportBundle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportArtifactResult {
    /// Reçu de commande canonique.
    pub receipt: CommandReceipt,
    /// Identifiant durable de l'export préparé.
    pub export_id: Uuid,
    /// Empreinte `SHA-256` de l'artefact d'export stocké en CAS (lisible via `read_verified_object_bytes`).
    pub artifact_hash: Sha256Digest,
    /// Taille en octets de l'artefact d'export.
    pub byte_length: u64,
    /// Liste des fichiers et empreintes inclus dans le manifeste d'export.
    pub manifest_files: Vec<ExportManifestFile>,
    /// Sources absentes ou masquées explicitement signalées.
    pub missing_sources: Vec<MissingSourceEntry>,
    /// Vrai si les champs sensibles ont été expurgés (jamais de secret embarqué).
    pub secrets_redacted: bool,
    /// Vrai si rejeu idempotent.
    pub replayed: bool,
}

/// Requête de lecture `ListReports`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListReportsQuery {
    /// Filtre optionnel par projet.
    pub project_id: Option<ProjectId>,
    /// Filtre optionnel par nature de sujet.
    pub subject_kind: Option<String>,
    /// Filtre optionnel par identifiant de sujet.
    pub subject_id: Option<String>,
    /// Filtre optionnel par format.
    pub format: Option<ReportFormat>,
    /// Nombre maximal d'éléments.
    pub limit: Option<u32>,
    /// Décalage de pagination.
    pub offset: Option<u32>,
}

/// Page paginée de rapports (`ListReports`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportPage {
    /// Rapports retournés.
    pub items: Vec<ReportSnapshotRecord>,
    /// Nombre total correspondant au filtre.
    pub total: u64,
    /// Décalage suivant s'il existe.
    pub next_offset: Option<u32>,
}

/// Différence observée sur une section lors de `CompareReports`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportSectionDiff {
    /// Nom de la section comparée.
    pub section: String,
    /// Statut (`unchanged`, `modified`, `added`, `removed`, `unavailable`).
    pub status: String,
    /// Empreinte dans le rapport gauche si disponible.
    pub left_digest: Option<Sha256Digest>,
    /// Empreinte dans le rapport droit si disponible.
    pub right_digest: Option<Sha256Digest>,
}

/// Résultat déterministe de `CompareReports`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportComparison {
    /// Identifiant du rapport gauche.
    pub left_report_id: Uuid,
    /// Identifiant du rapport droit.
    pub right_report_id: Uuid,
    /// Vrai si les empreintes CAS des deux rapports sont identiques.
    pub content_equal: bool,
    /// Séquence de capture du rapport gauche.
    pub left_as_of_sequence: Sequence,
    /// Séquence de capture du rapport droit.
    pub right_as_of_sequence: Sequence,
    /// Différences section par section.
    pub section_diffs: Vec<ReportSectionDiff>,
    /// Sources absentes rencontrées lors de la comparaison.
    pub missing_sources: Vec<MissingSourceEntry>,
}

/// Requête de lecture `GetActivitySnapshot`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivitySnapshotQuery {
    /// Filtre optionnel par projet.
    pub project_id: Option<ProjectId>,
    /// Nombre maximal d'événements récents à inclure.
    pub recent_events_limit: Option<u32>,
}

/// Résumé d'un run actif dans `GetActivitySnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityRunSummary {
    /// Identifiant du run.
    pub run_id: RunId,
    /// Mission associée.
    pub mission_id: String,
    /// Version de workflow engagée.
    pub workflow_version_id: String,
    /// État du run.
    pub state: String,
    /// Date de démarrage (ms UTC).
    pub started_at_ms: TimestampMs,
}

/// Résumé d'une invocation active dans `GetActivitySnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityInvocationSummary {
    /// Identifiant d'invocation.
    pub invocation_id: String,
    /// Agent associé.
    pub agent_id: String,
    /// État de l'invocation.
    pub state: String,
    /// Motif d'attente éventuel.
    pub wait_reason: Option<String>,
    /// Date de création (ms UTC).
    pub created_at_ms: TimestampMs,
}

/// Résumé d'une mission dans `GetActivitySnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityMissionSummary {
    /// Identifiant de la mission.
    pub mission_id: String,
    /// Projet propriétaire.
    pub project_id: ProjectId,
    /// État de la mission.
    pub state: String,
    /// Révision courante.
    pub revision: Revision,
}

/// Résumé d'une alerte active dans `GetActivitySnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityAlertSummary {
    /// Identifiant d'alerte.
    pub alert_id: String,
    /// Nature de l'alerte.
    pub kind: String,
    /// Sévérité (`info`, `warning`, `error`, `blocking`).
    pub severity: String,
    /// Vrai si bloquante.
    pub blocking: bool,
    /// Titre affichable.
    pub title: String,
    /// Date de création (ms UTC).
    pub created_at_ms: TimestampMs,
}

/// Entrée d'événement exposée par `GetActivitySnapshot` et `SearchEvents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityEventItem {
    /// Séquence monotone dans le flux.
    pub sequence: Sequence,
    /// Identifiant unique de l'événement.
    pub event_id: Uuid,
    /// Flux d'origine.
    pub stream_id: StreamId,
    /// Type d'agrégat.
    pub aggregate_type: String,
    /// Identifiant d'agrégat.
    pub aggregate_id: String,
    /// Révision d'agrégat.
    pub aggregate_revision: Revision,
    /// Type métier de l'événement.
    pub event_type: String,
    /// Projet associé éventuel.
    pub project_id: Option<ProjectId>,
    /// Acteur émetteur.
    pub actor_id: String,
    /// Horodatage d'occurrence (ms UTC).
    pub occurred_at_ms: TimestampMs,
    /// Horodatage d'enregistrement (ms UTC).
    pub recorded_at_ms: TimestampMs,
    /// État du payload (`full` ou `tombstone`).
    pub payload_state: String,
    /// Charge JSON de l'événement.
    pub payload_json: Value,
    /// Nature causale.
    pub causation_kind: String,
    /// Identifiant causal.
    pub causation_id: String,
    /// Identifiant de corrélation.
    pub correlation_id: String,
}

/// Synthèse cohérente d'activité (`GetActivitySnapshot`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivitySnapshot {
    /// Comptage des `workflow_runs` par état.
    pub runs_by_state: BTreeMap<String, u64>,
    /// Runs non terminaux courants.
    pub active_runs: Vec<ActivityRunSummary>,
    /// Comptage des `invocations` par état.
    pub invocations_by_state: BTreeMap<String, u64>,
    /// Invocations non terminales courantes.
    pub active_invocations: Vec<ActivityInvocationSummary>,
    /// Comptage des `missions` par état.
    pub missions_by_state: BTreeMap<String, u64>,
    /// Missions non terminales courantes.
    pub active_missions: Vec<ActivityMissionSummary>,
    /// Nombre d'alertes actives.
    pub active_alerts_count: u64,
    /// Nombre d'alertes actives bloquantes.
    pub blocking_alerts_count: u64,
    /// Alertes actives récentes.
    pub active_alerts: Vec<ActivityAlertSummary>,
    /// Événements récents du journal.
    pub recent_events: Vec<ActivityEventItem>,
}

/// Requête de lecture `ReadEvidence`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadEvidenceQuery {
    /// Filtre exact sur un identifiant de preuve.
    pub evidence_id: Option<Uuid>,
    /// Filtre optionnel par run.
    pub run_id: Option<RunId>,
    /// Filtre optionnel par action.
    pub action_id: Option<ActionId>,
    /// Filtre optionnel par catégorie stricte (`observation`, `claim`, `judgment`).
    pub kind: Option<EvidenceKind>,
    /// Filtre optionnel par disponibilité (`available`, `purged`, `unavailable`).
    pub availability: Option<String>,
    /// Nombre maximal d'entrées.
    pub limit: Option<u32>,
    /// Décalage de pagination.
    pub offset: Option<u32>,
}

/// Vue typée d'une preuve lue par `ReadEvidence`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceRecordView {
    /// Identifiant durable de la preuve.
    pub evidence_id: Uuid,
    /// Catégorie stricte (`observation`, `claim` ou `judgment`).
    pub kind: EvidenceKind,
    /// Action associée éventuelle.
    pub action_id: Option<ActionId>,
    /// Run associé éventuel.
    pub run_id: Option<RunId>,
    /// Référence exacte du snapshot.
    pub snapshot_ref: Option<String>,
    /// Empreinte `SHA-256` de l'objet CAS.
    pub object_hash: Sha256Digest,
    /// Principal producteur.
    pub producer_id: String,
    /// Horodatage d'observation/production (ms UTC).
    pub observed_at_ms: TimestampMs,
    /// Version de schéma de la preuve.
    pub schema_version: u32,
    /// Preuve remplacée éventuelle.
    pub supersedes_id: Option<Uuid>,
    /// Disponibilité (`available`, `purged`, `unavailable`).
    pub availability: String,
    /// État courant dans `object_records`.
    pub object_state: Option<String>,
    /// Taille en octets dans `object_records`.
    pub byte_length: Option<u64>,
    /// Type média dans `object_records`.
    pub media_type: Option<String>,
}

/// Résultat de `ReadEvidence` séparant explicitement `observations`, `claims` et `judgments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceReadPage {
    /// Observations durables émises par des producteurs fiables (`kind = 'observation'`).
    pub observations: Vec<EvidenceRecordView>,
    /// Déclarations de workers (`kind = 'claim'`), jamais confondues avec des observations.
    pub claims: Vec<EvidenceRecordView>,
    /// Jugements contractuels attribués (`kind = 'judgment'`).
    pub judgments: Vec<EvidenceRecordView>,
    /// Nombre total d'entrées correspondant au filtre.
    pub total: u64,
    /// Décalage suivant s'il existe.
    pub next_offset: Option<u32>,
}

/// Requête de lecture `SearchEvents`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchEventsQuery {
    /// Filtre optionnel par projet.
    pub project_id: Option<ProjectId>,
    /// Filtre optionnel par type d'agrégat.
    pub aggregate_type: Option<String>,
    /// Filtre optionnel par identifiant d'agrégat.
    pub aggregate_id: Option<String>,
    /// Filtre optionnel par type d'événement.
    pub event_type: Option<String>,
    /// Filtre optionnel par acteur.
    pub actor_id: Option<String>,
    /// Séquence minimale exclusive (`sequence > after_sequence`).
    pub after_sequence: Option<Sequence>,
    /// Séquence maximale inclusive (`sequence <= before_sequence`).
    pub before_sequence: Option<Sequence>,
    /// Borne basse d'enregistrement (ms UTC inclus).
    pub from_recorded_at_ms: Option<TimestampMs>,
    /// Borne haute d'enregistrement (ms UTC inclus).
    pub to_recorded_at_ms: Option<TimestampMs>,
    /// Filtre textuel optionnel sur `event_type` ou `payload_json`.
    pub text_contains: Option<String>,
    /// Tri décroissant par séquence si `true` (croissant par défaut).
    #[serde(default)]
    pub descending: bool,
    /// Nombre maximal d'événements retournés.
    pub limit: Option<u32>,
    /// Décalage de pagination.
    pub offset: Option<u32>,
}

/// Page paginée de résultats `SearchEvents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventSearchPage {
    /// Événements correspondants.
    pub items: Vec<ActivityEventItem>,
    /// Nombre total d'événements correspondants.
    pub total: u64,
    /// Décalage suivant s'il existe.
    pub next_offset: Option<u32>,
}

struct CapturedReportData {
    as_of_stream_id: StreamId,
    as_of_sequence: Sequence,
    access_policy_revision: Revision,
    missing_sources: Vec<MissingSourceEntry>,
    source_evidence_ids_json: String,
    rendered_bytes: Vec<u8>,
}

impl UnleashStore {
    /// Capture et scelle un rapport déterministe dans le CAS et `report_snapshots` (`CreateReportSnapshot`).
    ///
    /// # Errors
    /// Refuse toute frontière autre que `current_transactional_snapshot`, des champs vides,
    /// un principal inactif ou une lignée/idempotence invalide.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "Convention uniforme des commandes UnleashStore prenant la requête par valeur"
    )]
    pub fn create_report_snapshot(
        &self,
        req: CreateReportSnapshotRequest,
    ) -> Result<ReportSnapshotResult, StoreError> {
        if req.boundary != REPORT_BOUNDARY_CURRENT_SNAPSHOT {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "boundary '{}' non supportée en V1 (attendu '{REPORT_BOUNDARY_CURRENT_SNAPSHOT}')",
                    req.boundary
                ),
            });
        }
        if req.subject_kind.trim().is_empty()
            || req.subject_id.trim().is_empty()
            || req.sections.is_empty()
        {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message:
                    "CreateReportSnapshot exige subject_kind, subject_id et sections non vides"
                        .to_owned(),
            });
        }
        let command_digest = compute_request_command_digest("CreateReportSnapshot", &req)?;
        if let Some(replayed) = self.read_snapshot(|conn, _| {
            let Some(receipt) = check_command_replay_conn(
                conn,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                command_digest,
            )?
            else {
                return Ok(None);
            };
            let report_id = parse_prefixed_uuid(receipt.result_ref.as_deref(), "report:")?;
            let report = read_report_record_conn(conn, report_id)?;
            Ok(Some(ReportSnapshotResult {
                receipt,
                report,
                replayed: true,
            }))
        })? {
            return Ok(replayed);
        }

        let report_id = self.config().id_generator.new_uuid();
        let config = self.config().clone();
        for _ in 0..4 {
            let captured =
                self.read_snapshot(|conn, _| capture_report_snapshot_conn(conn, report_id, &req))?;
            let staged = stage_cas_bytes(
                self,
                &captured.rendered_bytes,
                req.format.media_type(),
                "report_snapshot",
                &report_id.to_string(),
                "content_hash",
            )?;

            let cfg_tx = config.clone();
            let req_tx = req.clone();
            let staged_tx = staged.clone();
            let outcome = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
                tx_insert_report_snapshot(
                    tx,
                    &cfg_tx,
                    now_ms,
                    &req_tx,
                    report_id,
                    &staged_tx,
                    &captured,
                    command_digest,
                )
            });
            match outcome {
                Ok(Some(res)) => {
                    if res.replayed {
                        release_staged_pin(self, &staged);
                    }
                    return Ok(res);
                }
                Ok(None) => {
                    // Le journal d'événements a avancé entre la capture lecture et la transaction
                    // writer : on libère le pin staging et on recapture un snapshot synchronisé.
                    release_staged_pin(self, &staged);
                }
                Err(err) => {
                    release_staged_pin(self, &staged);
                    return Err(err);
                }
            }
        }
        Err(StoreError::StorageBusy(
            "impossible de sceller le rapport sur un watermark cohérent après plusieurs tentatives"
                .to_owned(),
        ))
    }

    /// Prépare un artefact d'export expurgé pour un rapport scellé (`ExportReport`).
    ///
    /// # Errors
    /// Refuse toute destination autre que `client_stream`, un rapport absent (`HISTORY_UNAVAILABLE`)
    /// ou une lignée/idempotence invalide.
    #[expect(
        clippy::too_many_lines,
        reason = "Orchestration complète CAS + rédaction de secrets + conversion de format + reçu atomique pour ExportReport"
    )]
    pub fn export_report(
        &self,
        req: ExportReportRequest,
    ) -> Result<ExportArtifactResult, StoreError> {
        if req.destination_kind != EXPORT_DESTINATION_CLIENT_STREAM {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "destination_kind '{}' interdit (seul '{EXPORT_DESTINATION_CLIENT_STREAM}' est admis)",
                    req.destination_kind
                ),
            });
        }
        let command_digest = compute_request_command_digest("ExportReport", &req)?;
        if let Some(replayed) = self.try_replay_export(
            &req.actor_id,
            req.command_id,
            req.authority_generation,
            command_digest,
        )? {
            return Ok(replayed);
        }

        let config = self.config().clone();
        let (report, content_bytes, mut missing_sources) = self.read_snapshot(|conn, _| {
            let report = read_report_record_conn(conn, req.report_id)?;
            let mut missing = report.missing_sources.clone();
            let bytes = if let Ok(b) =
                read_verified_object_bytes_conn(conn, &config, report.content_hash)
            {
                Some(b)
            } else {
                missing.push(MissingSourceEntry {
                    kind: "report_content".to_owned(),
                    reference: report.content_hash.as_prefixed_str(),
                    reason: "unavailable".to_owned(),
                });
                None
            };
            Ok((report, bytes, missing))
        })?;

        let export_id = self.config().id_generator.new_uuid();
        let mut manifest_files = Vec::new();
        let report_payload_str = if let Some(raw_bytes) = content_bytes {
            let redacted_converted =
                redact_and_convert_report_bytes(&report, &raw_bytes, req.format)?;
            let sha = Sha256Digest::from_bytes(&redacted_converted);
            manifest_files.push(ExportManifestFile {
                path: format!("report-{}.{}", report.report_id, req.format.as_str()),
                media_type: req.format.media_type().to_owned(),
                byte_length: u64::try_from(redacted_converted.len()).unwrap_or(u64::MAX),
                sha256: sha,
            });
            Some(String::from_utf8_lossy(&redacted_converted).into_owned())
        } else {
            None
        };

        missing_sources.sort_by(|a, b| a.reference.cmp(&b.reference));
        missing_sources.dedup();

        let export_doc = json!({
            "schema_version": 1,
            "export_id": export_id,
            "kind": "report_export",
            "report_id": report.report_id,
            "format": req.format.as_str(),
            "as_of_stream_id": report.as_of_stream_id,
            "as_of_sequence": report.as_of_sequence,
            "secrets_redacted": true,
            "manifest_files": manifest_files,
            "missing_sources": missing_sources,
            "report_content": report_payload_str,
        });
        let export_bytes = unleash_protocol::canonicalize_to_vec(&export_doc)?;
        let staged = stage_cas_bytes(
            self,
            &export_bytes,
            "application/json",
            "artifact_export",
            &export_id.to_string(),
            "export_bundle",
        )?;

        let byte_length = u64::try_from(export_bytes.len()).unwrap_or(u64::MAX);
        let project_id = report.project_id;
        let staged_tx = staged.clone();
        let outcome = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            if let Some(replay) = check_command_replay_tx(
                tx,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                command_digest,
            )? {
                return reconstruct_export_result_from_receipt_conn(tx, &config, replay);
            }
            let artifact_hash = publish_staged_cas_tx(tx, &config, now_ms, &staged_tx)?;
            let result_ref = format!("export:{export_id}:{}", artifact_hash.as_prefixed_str());
            let committed = commit_event_and_receipt_tx(
                tx,
                &config,
                now_ms,
                command_digest,
                TxCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    authority_generation: req.authority_generation,
                    command_type: "ExportReport",
                    aggregate_type: "artifact_export",
                    aggregate_id: export_id,
                    project_id,
                    new_revision: Revision::new(1),
                    event_type: "ReportExported",
                    event_payload: json!({
                        "export_id": export_id,
                        "report_id": req.report_id,
                        "artifact_hash": artifact_hash.as_prefixed_str(),
                        "format": req.format.as_str(),
                    }),
                    sensitivity: Sensitivity::Project,
                    receipt_state: ReceiptState::Completed,
                    result_ref: Some(result_ref),
                },
            )?;
            Ok(ExportArtifactResult {
                receipt: committed.receipt,
                export_id,
                artifact_hash,
                byte_length,
                manifest_files,
                missing_sources,
                secrets_redacted: true,
                replayed: false,
            })
        });
        match &outcome {
            Ok(res) if !res.replayed => {}
            _ => release_staged_pin(self, &staged),
        }
        outcome
    }

    /// Prépare un artefact d'export expurgé pour une version exacte de registre ou de workflow (`ExportBundle`).
    ///
    /// # Errors
    /// Refuse toute destination autre que `client_stream`, une cible absente ou une lignée/idempotence invalide.
    #[expect(
        clippy::too_many_lines,
        reason = "Orchestration complète CAS + redaction de secrets + reçu atomique pour ExportBundle"
    )]
    pub fn export_bundle(
        &self,
        req: ExportBundleRequest,
    ) -> Result<ExportArtifactResult, StoreError> {
        if req.destination_kind != EXPORT_DESTINATION_CLIENT_STREAM {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: format!(
                    "destination_kind '{}' interdit (seul '{EXPORT_DESTINATION_CLIENT_STREAM}' est admis)",
                    req.destination_kind
                ),
            });
        }
        let command_digest = compute_request_command_digest("ExportBundle", &req)?;
        if let Some(replayed) = self.try_replay_export(
            &req.actor_id,
            req.command_id,
            req.authority_generation,
            command_digest,
        )? {
            return Ok(replayed);
        }

        let config = self.config().clone();
        let (target_meta, target_hash, target_bytes, mut missing_sources) = self
            .read_snapshot(|conn, _| read_export_bundle_source_conn(conn, &config, &req.target))?;

        let export_id = self.config().id_generator.new_uuid();
        let mut manifest_files = Vec::new();
        let bundle_content_json = if let Some(raw) = target_bytes {
            let parsed: Value = serde_json::from_slice(&raw)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned()));
            let redacted = redact_secrets_in_json(parsed);
            // Empreinte et taille calculées APRÈS rédaction des secrets (F016 E3).
            let redacted_bytes = unleash_protocol::canonicalize_to_vec(&redacted)?;
            let sha = Sha256Digest::from_bytes(&redacted_bytes);
            manifest_files.push(ExportManifestFile {
                path: "bundle.json".to_owned(),
                media_type: "application/json".to_owned(),
                byte_length: u64::try_from(redacted_bytes.len()).unwrap_or(u64::MAX),
                sha256: sha,
            });
            Some(redacted)
        } else {
            missing_sources.push(MissingSourceEntry {
                kind: "bundle_content".to_owned(),
                reference: target_hash.as_prefixed_str(),
                reason: "unavailable".to_owned(),
            });
            None
        };

        let export_doc = json!({
            "schema_version": 1,
            "export_id": export_id,
            "kind": "bundle_export",
            "target": target_meta,
            "secrets_redacted": true,
            "manifest_files": manifest_files,
            "missing_sources": missing_sources,
            "bundle_content": bundle_content_json,
        });
        let export_bytes = unleash_protocol::canonicalize_to_vec(&export_doc)?;
        let staged = stage_cas_bytes(
            self,
            &export_bytes,
            "application/json",
            "artifact_export",
            &export_id.to_string(),
            "export_bundle",
        )?;

        let byte_length = u64::try_from(export_bytes.len()).unwrap_or(u64::MAX);
        let project_id = req.project_id;
        let staged_tx = staged.clone();
        let outcome = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now_ms| {
            if let Some(replay) = check_command_replay_tx(
                tx,
                &req.actor_id,
                req.command_id,
                req.authority_generation,
                command_digest,
            )? {
                return reconstruct_export_result_from_receipt_conn(tx, &config, replay);
            }
            let artifact_hash = publish_staged_cas_tx(tx, &config, now_ms, &staged_tx)?;
            let result_ref = format!("export:{export_id}:{}", artifact_hash.as_prefixed_str());
            let committed = commit_event_and_receipt_tx(
                tx,
                &config,
                now_ms,
                command_digest,
                TxCommandMeta {
                    actor_id: &req.actor_id,
                    command_id: req.command_id,
                    request_id: req.request_id,
                    authority_generation: req.authority_generation,
                    command_type: "ExportBundle",
                    aggregate_type: "artifact_export",
                    aggregate_id: export_id,
                    project_id,
                    new_revision: Revision::new(1),
                    event_type: "BundleExported",
                    event_payload: json!({
                        "export_id": export_id,
                        "target": req.target,
                        "artifact_hash": artifact_hash.as_prefixed_str(),
                    }),
                    sensitivity: Sensitivity::Project,
                    receipt_state: ReceiptState::Completed,
                    result_ref: Some(result_ref),
                },
            )?;
            Ok(ExportArtifactResult {
                receipt: committed.receipt,
                export_id,
                artifact_hash,
                byte_length,
                manifest_files,
                missing_sources,
                secrets_redacted: true,
                replayed: false,
            })
        });
        match &outcome {
            Ok(res) if !res.replayed => {}
            _ => release_staged_pin(self, &staged),
        }
        outcome
    }

    /// Relit un rapport déjà scellé (`GetReportSnapshot`).
    ///
    /// # Errors
    /// Retourne `NotFoundOrHidden/HISTORY_UNAVAILABLE` si le rapport est absent.
    pub fn get_report_snapshot(
        &self,
        report_id: Uuid,
    ) -> Result<SnapshotProjection<ReportSnapshotDetail>, StoreError> {
        let config = self.config().clone();
        self.project_snapshot(move |conn| read_report_detail_conn(conn, &config, report_id))
    }

    /// Liste les rapports scellés filtrés et paginés (`ListReports`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn list_reports(
        &self,
        query: ListReportsQuery,
    ) -> Result<SnapshotProjection<ReportPage>, StoreError> {
        self.project_snapshot(move |conn| list_reports_conn(conn, &query))
    }

    /// Compare deux rapports immuables section par section (`CompareReports`).
    ///
    /// # Errors
    /// Retourne `NotFoundOrHidden/HISTORY_UNAVAILABLE` si l'un des rapports est absent.
    pub fn compare_reports(
        &self,
        left_report_id: Uuid,
        right_report_id: Uuid,
    ) -> Result<SnapshotProjection<ReportComparison>, StoreError> {
        let config = self.config().clone();
        self.project_snapshot(move |conn| {
            compare_reports_conn(conn, &config, left_report_id, right_report_id)
        })
    }

    /// Synthétise l'activité réelle (runs, invocations, missions, alertes, événements) dans un snapshot cohérent (`GetActivitySnapshot`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn get_activity_snapshot(
        &self,
        query: ActivitySnapshotQuery,
    ) -> Result<SnapshotProjection<ActivitySnapshot>, StoreError> {
        self.project_snapshot(move |conn| read_activity_snapshot_conn(conn, &query))
    }

    /// Lit les preuves en séparant explicitement `observation`, `claim` et `judgment` (`ReadEvidence`).
    ///
    /// # Errors
    /// Retourne `NotFoundOrHidden/EVIDENCE_MISSING` si un `evidence_id` exact demandé est absent.
    pub fn read_evidence(
        &self,
        query: ReadEvidenceQuery,
    ) -> Result<SnapshotProjection<EvidenceReadPage>, StoreError> {
        self.project_snapshot(move |conn| read_evidence_conn(conn, &query))
    }

    /// Recherche paginée et filtrée dans le journal durable `events` (`SearchEvents`).
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture échoue.
    pub fn search_events(
        &self,
        query: SearchEventsQuery,
    ) -> Result<SnapshotProjection<EventSearchPage>, StoreError> {
        self.project_snapshot(move |conn| search_events_conn(conn, &query))
    }

    fn try_replay_export(
        &self,
        actor_id: &ActorId,
        command_id: CommandId,
        authority_generation: AuthorityGeneration,
        command_digest: Sha256Digest,
    ) -> Result<Option<ExportArtifactResult>, StoreError> {
        let config = self.config().clone();
        self.read_snapshot(|conn, _| {
            let Some(receipt) = check_command_replay_conn(
                conn,
                actor_id,
                command_id,
                authority_generation,
                command_digest,
            )?
            else {
                return Ok(None);
            };
            reconstruct_export_result_from_receipt_conn(conn, &config, receipt).map(Some)
        })
    }
}

fn reconstruct_export_result_from_receipt_conn(
    conn: &Connection,
    config: &StoreConfig,
    receipt: CommandReceipt,
) -> Result<ExportArtifactResult, StoreError> {
    let result_ref = receipt.result_ref.as_deref().ok_or_else(|| {
        StoreError::InvariantViolation("result_ref absent sur reçu d'export".to_owned())
    })?;
    let rest = result_ref.strip_prefix("export:").ok_or_else(|| {
        StoreError::InvariantViolation(format!("result_ref d'export invalide : '{result_ref}'"))
    })?;
    let (id_part, hash_part) = rest.split_once(':').ok_or_else(|| {
        StoreError::InvariantViolation(format!(
            "format result_ref d'export invalide : '{result_ref}'"
        ))
    })?;
    let export_id = parse_uuid(id_part)?;
    let artifact_hash: Sha256Digest = hash_part.parse()?;
    let bytes = read_verified_object_bytes_conn(conn, config, artifact_hash)?;
    let parsed: Value = serde_json::from_slice(&bytes)?;
    let manifest_files: Vec<ExportManifestFile> =
        serde_json::from_value(parsed.get("manifest_files").cloned().unwrap_or(json!([])))?;
    let missing_sources: Vec<MissingSourceEntry> =
        serde_json::from_value(parsed.get("missing_sources").cloned().unwrap_or(json!([])))?;
    Ok(ExportArtifactResult {
        receipt,
        export_id,
        artifact_hash,
        byte_length: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        manifest_files,
        missing_sources,
        secrets_redacted: true,
        replayed: true,
    })
}

/// Sections métier calculées nativement dans les rapports V1 (`D016-01`).
pub const SUPPORTED_REPORT_SECTIONS: [&str; 6] = [
    "outcome",
    "deliverables",
    "evidence",
    "discovery",
    "uncertainties",
    "costs",
];

/// Indique si une section de rapport dispose d'un calculateur natif V1.
#[must_use]
pub fn is_supported_report_section(section: &str) -> bool {
    SUPPORTED_REPORT_SECTIONS.contains(&section)
}

/// Résumé textuel optionnel de la section `costs` d'un rapport (`ListReports.cost_summary`).
///
/// Retourne `None` lorsque aucun usage ou réservation de coût n'est enregistré (`none_recorded`),
/// évitant tout faux zéro chiffré, et distingue explicitement les coûts inconnus.
#[must_use]
pub fn summarize_report_costs_value(costs_val: &Value) -> Option<String> {
    let coverage = costs_val.get("coverage").and_then(Value::as_str);
    if coverage == Some("none_recorded") {
        return None;
    }
    let reported = costs_val.get("reported_micros").and_then(Value::as_i64);
    let reserved = costs_val.get("reserved_micros").and_then(Value::as_i64);
    let unknown_count = costs_val
        .get("unknown_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut parts = Vec::new();
    if let Some(micros) = reported {
        parts.push(format!("{micros} µUSD settled"));
    }
    if let Some(micros) = reserved
        && micros >= 0
    {
        parts.push(format!("{micros} µUSD reserved"));
    }
    if unknown_count > 0 {
        parts.push(format!("{unknown_count} unknown"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

const EVIDENCE_SCOPE_JOIN_AND_WHERE: &str = "
    FROM evidence e
    LEFT JOIN workflow_runs r ON r.run_id = e.run_id
    LEFT JOIN missions m ON m.mission_id = r.mission_id
    LEFT JOIN actions a ON a.action_id = e.action_id
    LEFT JOIN workflow_runs ar ON ar.run_id = a.run_id
    LEFT JOIN missions am ON am.mission_id = ar.mission_id
   WHERE (?1 IS NULL OR COALESCE(m.project_id, a.project_id, am.project_id) = ?1)
     AND (
           (?2 IN ('run', 'automation') AND COALESCE(e.run_id, a.run_id) = ?3)
        OR (?2 = 'mission' AND COALESCE(r.mission_id, ar.mission_id) = ?3)
        OR (?2 = 'goal' AND COALESCE(m.goal_id, am.goal_id) = ?3)
        OR (?2 = 'project' AND COALESCE(m.project_id, a.project_id, am.project_id) = ?3)
        OR (?2 = 'action' AND e.action_id = ?3)
        OR (?2 NOT IN ('run', 'automation', 'mission', 'goal', 'project', 'action')
            AND a.subject_kind = ?2 AND a.subject_id = ?3)
     )";

const ACTION_SCOPE_JOIN_AND_WHERE: &str = "
    FROM actions a
    LEFT JOIN workflow_runs ar ON ar.run_id = a.run_id
    LEFT JOIN missions am ON am.mission_id = ar.mission_id
   WHERE (?1 IS NULL OR COALESCE(a.project_id, am.project_id) = ?1)
     AND (
           (?2 IN ('run', 'automation') AND a.run_id = ?3)
        OR (?2 = 'mission' AND (ar.mission_id = ?3 OR (a.subject_kind = 'mission' AND a.subject_id = ?3)))
        OR (?2 = 'goal' AND am.goal_id = ?3)
        OR (?2 = 'project' AND COALESCE(a.project_id, am.project_id) = ?3)
        OR (?2 = 'action' AND a.action_id = ?3)
        OR (?2 IN ('global', 'daemon'))
        OR (?2 NOT IN ('run', 'automation', 'mission', 'goal', 'project', 'action', 'global', 'daemon')
            AND a.subject_kind = ?2 AND a.subject_id = ?3)
     )";

fn compute_outcome_section_conn(
    conn: &Connection,
    proj: Option<&str>,
    req: &CreateReportSnapshotRequest,
) -> Result<Value, StoreError> {
    let decision_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM domain_decisions
          WHERE (?1 IS NULL OR project_id = ?1)
            AND subject_kind = ?2 AND subject_id = ?3",
        params![proj, req.subject_kind, req.subject_id],
        |r| r.get(0),
    )?;
    let latest_verdict: Option<String> = conn
        .query_row(
            "SELECT verdict FROM domain_decisions
              WHERE (?1 IS NULL OR project_id = ?1)
                AND subject_kind = ?2 AND subject_id = ?3
              ORDER BY (SELECT last_event_seq FROM command_receipts
                         WHERE receipt_id = domain_decisions.command_receipt_id) DESC,
                       reviewed_revision DESC, created_at_ms DESC, decision_id DESC
              LIMIT 1",
            params![proj, req.subject_kind, req.subject_id],
            |r| r.get(0),
        )
        .optional()?;
    let (runs_total, runs_succeeded, runs_failed, runs_cancelled, runs_active): (
        i64,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    ) = conn.query_row(
        "SELECT COUNT(*),
                SUM(CASE WHEN r.state = 'succeeded' THEN 1 ELSE 0 END),
                SUM(CASE WHEN r.state = 'failed' THEN 1 ELSE 0 END),
                SUM(CASE WHEN r.state = 'cancelled' THEN 1 ELSE 0 END),
                SUM(CASE WHEN r.state NOT IN ('succeeded', 'failed', 'cancelled') THEN 1 ELSE 0 END)
           FROM workflow_runs r
           JOIN missions m ON m.mission_id = r.mission_id
          WHERE (?1 IS NULL OR m.project_id = ?1)
            AND (
                 (?2 IN ('run', 'automation') AND r.run_id = ?3)
              OR (?2 = 'mission' AND r.mission_id = ?3)
              OR (?2 = 'goal' AND m.goal_id = ?3)
              OR (?2 = 'project' AND m.project_id = ?3)
              OR (?2 IN ('global', 'daemon'))
            )",
        params![proj, req.subject_kind, req.subject_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    Ok(json!({
        "status": "complete",
        "subject_kind": req.subject_kind,
        "subject_id": req.subject_id,
        "decisions_count": decision_count,
        "latest_verdict": latest_verdict,
        "runs": {
            "total": runs_total,
            "succeeded": runs_succeeded.unwrap_or(0),
            "failed": runs_failed.unwrap_or(0),
            "cancelled": runs_cancelled.unwrap_or(0),
            "active": runs_active.unwrap_or(0),
        },
    }))
}

fn compute_deliverables_section_conn(
    conn: &Connection,
    proj: Option<&str>,
    req: &CreateReportSnapshotRequest,
) -> Result<Value, StoreError> {
    let items_sql = format!(
        "SELECT a.action_id, a.action_type, a.state, a.subject_kind, a.subject_id
           {ACTION_SCOPE_JOIN_AND_WHERE}
          ORDER BY a.created_at_ms ASC, a.action_id ASC
          LIMIT 50"
    );
    let mut items_stmt = conn.prepare(&items_sql)?;
    let action_rows = items_stmt
        .query_map(params![proj, req.subject_kind, req.subject_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let items_total_sql = format!("SELECT COUNT(*) {ACTION_SCOPE_JOIN_AND_WHERE}");
    let items_total: i64 = conn.query_row(
        &items_total_sql,
        params![proj, req.subject_kind, req.subject_id],
        |r| r.get(0),
    )?;
    let items: Vec<Value> = action_rows
        .into_iter()
        .map(|(action_id, action_type, state, sk, sid)| {
            json!({
                "action_id": action_id,
                "action_type": action_type,
                "state": state,
                "subject_kind": sk,
                "subject_id": sid,
            })
        })
        .collect();

    let pub_sql = format!(
        "SELECT ip.publication_id, ip.repo_id, ip.target_ref, ip.state, ip.reconciliation_status,
                COUNT(*) OVER ()
           FROM integration_publications ip
           JOIN (
                SELECT a.action_id AS scoped_action_id
                  {ACTION_SCOPE_JOIN_AND_WHERE}
           ) sa ON sa.scoped_action_id = ip.action_id
          ORDER BY ip.created_at_ms ASC, ip.publication_id ASC
          LIMIT 50"
    );
    let mut pub_stmt = conn.prepare(&pub_sql)?;
    let mut publications_count = 0_i64;
    let publications: Vec<Value> = pub_stmt
        .query_map(params![proj, req.subject_kind, req.subject_id], |r| {
            publications_count = r.get(5)?;
            Ok(json!({
                "publication_id": r.get::<_, String>(0)?,
                "repo_id": r.get::<_, String>(1)?,
                "target_ref": r.get::<_, String>(2)?,
                "state": r.get::<_, String>(3)?,
                "reconciliation_status": r.get::<_, Option<String>>(4)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let snapshots_count: i64 = if let Some(pid) = proj {
        conn.query_row(
            "SELECT COUNT(*) FROM source_snapshots WHERE project_id = ?1 AND state = 'live'",
            [pid],
            |r| r.get(0),
        )?
    } else {
        0
    };

    Ok(json!({
        "status": "complete",
        "items": items,
        "items_count": items_total,
        "publications": publications,
        "publications_count": publications_count,
        "snapshots_count": snapshots_count,
    }))
}

fn compute_discovery_section_conn(
    conn: &Connection,
    proj: Option<&str>,
    req: &CreateReportSnapshotRequest,
) -> Result<Value, StoreError> {
    let mut stmt = conn.prepare(
        "WITH selected_uses AS (
         SELECT du.use_id, du.discovery_receipt_id, du.use_kind, du.target_kind,
                du.target_id, du.target_version, du.action_id, du.recorded_at_ms
           FROM discovery_uses du
           LEFT JOIN actions a ON a.action_id = du.action_id
           LEFT JOIN workflow_runs ar ON ar.run_id = a.run_id
           LEFT JOIN missions am ON am.mission_id = ar.mission_id
          WHERE (?1 IS NULL OR du.project_id = ?1)
            AND (
                 (?2 IN ('run', 'automation') AND a.run_id = ?3)
              OR (?2 = 'mission' AND (ar.mission_id = ?3 OR (du.target_kind = 'mission' AND du.target_id = ?3)))
              OR (?2 = 'goal' AND (am.goal_id = ?3 OR (du.target_kind = 'goal' AND du.target_id = ?3)))
              OR (?2 = 'project' AND du.project_id = ?3)
              OR (?2 = 'action' AND du.action_id = ?3)
              OR (?2 IN ('global', 'daemon'))
              OR (?2 NOT IN ('run', 'automation', 'mission', 'goal', 'project', 'action', 'global', 'daemon')
                  AND ((du.target_kind = ?2 AND du.target_id = ?3)
                       OR (a.subject_kind = ?2 AND a.subject_id = ?3)))
            )
        )
        SELECT use_id, discovery_receipt_id, use_kind, target_kind,
               target_id, target_version, action_id,
               (SELECT COUNT(*) FROM selected_uses),
               (SELECT COUNT(DISTINCT discovery_receipt_id) FROM selected_uses)
          FROM selected_uses
         ORDER BY recorded_at_ms ASC, use_id ASC
         LIMIT 50",
    )?;
    let mut uses_count = 0_i64;
    let mut distinct_receipts_count = 0_i64;
    let uses_rows = stmt
        .query_map(params![proj, req.subject_kind, req.subject_id], |r| {
            uses_count = r.get(7)?;
            distinct_receipts_count = r.get(8)?;
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let uses: Vec<Value> = uses_rows
        .into_iter()
        .map(
            |(use_id, receipt_id, use_kind, target_kind, target_id, target_ver, action_id)| {
                json!({
                    "use_id": use_id,
                    "discovery_receipt_id": receipt_id,
                    "use_kind": use_kind,
                    "target_kind": target_kind,
                    "target_id": target_id,
                    "target_version": target_ver,
                    "action_id": action_id,
                })
            },
        )
        .collect();
    Ok(json!({
        "status": "complete",
        "uses_count": uses_count,
        "distinct_receipts_count": distinct_receipts_count,
        "uses": uses,
    }))
}

fn compute_costs_section_conn(
    conn: &Connection,
    proj: Option<&str>,
    req: &CreateReportSnapshotRequest,
) -> Result<Value, StoreError> {
    let cost_sql = format!(
        "SELECT dedup.currency,
                COUNT(*),
                SUM(CASE WHEN dedup.has_settled = 1 THEN 1 ELSE 0 END),
                SUM(CASE WHEN dedup.has_settled = 1 THEN dedup.settled_micros ELSE 0 END),
                SUM(CASE WHEN dedup.has_settled = 0 AND dedup.has_held = 1 THEN 1 ELSE 0 END),
                SUM(CASE WHEN dedup.has_settled = 0 AND dedup.has_held = 1 THEN dedup.reserved_micros ELSE 0 END),
                SUM(CASE WHEN dedup.is_unknown = 1 THEN 1 ELSE 0 END)
           FROM (
                SELECT bacc.currency AS currency,
                       br.action_id AS action_id,
                       MAX(CASE WHEN br.state = 'unknown'
                                  OR (br.state = 'settled' AND br.settled_micros IS NULL)
                                  OR sa.action_state = 'cancel_requested'
                                  OR (sa.action_state = 'outcome_unknown'
                                      AND COALESCE(sa.disposition, '') != 'external_effect_confirmed_by_evidence')
                                THEN 1 ELSE 0 END) AS is_unknown,
                       MAX(CASE WHEN br.state = 'settled' AND br.settled_micros IS NOT NULL THEN 1 ELSE 0 END) AS has_settled,
                       MAX(CASE WHEN br.state = 'settled' AND br.settled_micros IS NOT NULL THEN br.settled_micros ELSE 0 END) AS settled_micros,
                       MAX(CASE WHEN br.state IN ('held', 'unknown') THEN 1 ELSE 0 END) AS has_held,
                       MAX(CASE WHEN br.state IN ('held', 'unknown') THEN br.reserved_micros ELSE 0 END) AS reserved_micros
                  FROM budget_reservations br
                  JOIN budget_accounts bacc ON bacc.account_id = br.account_id
                  JOIN (
                       SELECT a.action_id AS scoped_action_id, a.state AS action_state, a.disposition
                         {ACTION_SCOPE_JOIN_AND_WHERE}
                  ) sa ON sa.scoped_action_id = br.action_id
                 GROUP BY br.action_id, bacc.currency
           ) dedup
          GROUP BY dedup.currency
          ORDER BY dedup.currency ASC"
    );
    let mut cost_stmt = conn.prepare(&cost_sql)?;
    let currency_rows = cost_stmt
        .query_map(params![proj, req.subject_kind, req.subject_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, Option<i64>>(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mc_sql = format!(
        "SELECT COUNT(*),
                SUM(CASE WHEN NOT EXISTS (
                    SELECT 1 FROM budget_reservations br WHERE br.action_id = mc.action_id
                ) THEN 1 ELSE 0 END)
           FROM model_calls mc
           JOIN (
                SELECT a.action_id AS scoped_action_id
                  {ACTION_SCOPE_JOIN_AND_WHERE}
           ) sa ON sa.scoped_action_id = mc.action_id"
    );
    let (model_calls_count, unbacked_calls): (i64, Option<i64>) = conn.query_row(
        &mc_sql,
        params![proj, req.subject_kind, req.subject_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let unbacked_calls_u64 = u64::try_from(unbacked_calls.unwrap_or(0)).unwrap_or(0);

    let (
        total_reservations,
        total_settled_count,
        total_settled_micros,
        total_held_count,
        total_held_micros,
        total_unknown_res,
        by_currency,
    ) = summarize_currency_cost_rows(currency_rows);

    let unknown_total = total_unknown_res.saturating_add(unbacked_calls_u64);
    if total_reservations == 0 && model_calls_count == 0 {
        return Ok(json!({
            "status": "complete",
            "coverage": "none_recorded",
            "reported_micros": Value::Null,
            "reserved_micros": Value::Null,
            "unknown_count": 0,
            "model_calls_count": 0,
            "by_currency": [],
        }));
    }

    let (status, coverage) = if unknown_total > 0 {
        ("partial", "partial")
    } else {
        ("complete", "complete")
    };
    Ok(json!({
        "status": status,
        "coverage": coverage,
        "reported_micros": if total_settled_count > 0 { Value::from(total_settled_micros) } else { Value::Null },
        "reserved_micros": if total_held_count > 0 { Value::from(total_held_micros) } else { Value::Null },
        "unknown_count": unknown_total,
        "model_calls_count": model_calls_count,
        "by_currency": by_currency,
    }))
}

type CurrencyRow = (
    String,
    i64,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

fn summarize_currency_cost_rows(
    currency_rows: Vec<CurrencyRow>,
) -> (i64, i64, i64, i64, i64, u64, Vec<Value>) {
    let mut total_reservations = 0_i64;
    let mut total_settled_count = 0_i64;
    let mut total_settled_micros = 0_i64;
    let mut total_held_count = 0_i64;
    let mut total_held_micros = 0_i64;
    let mut total_unknown_res = 0_u64;
    let mut by_currency = Vec::with_capacity(currency_rows.len());

    for (currency, res_cnt, set_cnt, set_sum, held_cnt, held_sum, unk_cnt) in currency_rows {
        let s_cnt = set_cnt.unwrap_or(0);
        let s_sum = set_sum.unwrap_or(0);
        let h_cnt = held_cnt.unwrap_or(0);
        let h_sum = held_sum.unwrap_or(0);
        let u_cnt = u64::try_from(unk_cnt.unwrap_or(0)).unwrap_or(0);
        total_reservations += res_cnt;
        total_settled_count += s_cnt;
        total_settled_micros += s_sum;
        total_held_count += h_cnt;
        total_held_micros += h_sum;
        total_unknown_res = total_unknown_res.saturating_add(u_cnt);
        by_currency.push(json!({
            "currency": currency,
            "reservations_count": res_cnt,
            "reported_micros": if s_cnt > 0 { Value::from(s_sum) } else { Value::Null },
            "reserved_micros": if h_cnt > 0 { Value::from(h_sum) } else { Value::Null },
            "unknown_count": u_cnt,
        }));
    }

    (
        total_reservations,
        total_settled_count,
        total_settled_micros,
        total_held_count,
        total_held_micros,
        total_unknown_res,
        by_currency,
    )
}

fn collect_evidence_counts_and_missing(
    conn: &Connection,
    proj: Option<&str>,
    req: &CreateReportSnapshotRequest,
) -> Result<(i64, i64, i64, Vec<MissingSourceEntry>), StoreError> {
    let count_sql = format!(
        "SELECT COUNT(*) {EVIDENCE_SCOPE_JOIN_AND_WHERE} AND e.kind = ?4 AND e.availability = 'available'"
    );
    let obs_count: i64 = conn.query_row(
        &count_sql,
        params![proj, req.subject_kind, req.subject_id, "observation"],
        |r| r.get(0),
    )?;
    let claim_count: i64 = conn.query_row(
        &count_sql,
        params![proj, req.subject_kind, req.subject_id, "claim"],
        |r| r.get(0),
    )?;
    let judgment_count: i64 = conn.query_row(
        &count_sql,
        params![proj, req.subject_kind, req.subject_id, "judgment"],
        |r| r.get(0),
    )?;

    let mut missing_sources = Vec::new();
    let missing_sql = format!(
        "SELECT e.evidence_id, e.availability {EVIDENCE_SCOPE_JOIN_AND_WHERE} AND e.availability != 'available' ORDER BY e.evidence_id ASC LIMIT 50"
    );
    let mut missing_stmt = conn.prepare(&missing_sql)?;
    let missing_rows = missing_stmt
        .query_map(params![proj, req.subject_kind, req.subject_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (ev_id, avail) in missing_rows {
        missing_sources.push(MissingSourceEntry {
            kind: "evidence".to_owned(),
            reference: ev_id,
            reason: avail,
        });
    }
    Ok((obs_count, claim_count, judgment_count, missing_sources))
}

fn capture_report_snapshot_conn(
    conn: &Connection,
    report_id: Uuid,
    req: &CreateReportSnapshotRequest,
) -> Result<CapturedReportData, StoreError> {
    let daemon = read_daemon_state_conn(conn)?;
    let max_seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
        [daemon.stream_id.to_string()],
        |r| r.get(0),
    )?;
    let as_of_sequence = Sequence::new(u64::try_from(max_seq).unwrap_or(0));

    let policy_rev: i64 = conn.query_row(
        "SELECT COALESCE(MAX(revision), 0) FROM security_policies",
        [],
        |r| r.get(0),
    )?;
    let access_policy_revision = Revision::new(u64::try_from(policy_rev).unwrap_or(0));

    let proj = req.project_id.map(|id| id.to_string());
    let (obs_count, claim_count, judgment_count, missing_sources) =
        collect_evidence_counts_and_missing(conn, proj.as_deref(), req)?;

    let blocking_alerts: i64 = conn.query_row(
        "SELECT COUNT(*) FROM alerts
          WHERE state = 'active' AND blocking = 1
            AND (?1 IS NULL OR project_id = ?1)",
        params![proj],
        |r| r.get(0),
    )?;
    let unk_sql = format!(
        "SELECT COUNT(*) {ACTION_SCOPE_JOIN_AND_WHERE} AND a.state = 'outcome_unknown'
         AND COALESCE(a.disposition, '') != 'external_effect_confirmed_by_evidence'"
    );
    let unknown_actions_count: i64 = conn.query_row(
        &unk_sql,
        params![proj, req.subject_kind, req.subject_id],
        |r| r.get(0),
    )?;

    let (section_map, all_sections_complete) = build_report_sections_conn(
        conn,
        proj.as_deref(),
        req,
        as_of_sequence,
        (obs_count, claim_count, judgment_count),
        (blocking_alerts, unknown_actions_count),
        &missing_sources,
    )?;
    let overall_status = if missing_sources.is_empty() && all_sections_complete {
        "complete"
    } else {
        "partial"
    };

    let payload_value = json!({
        "schema_version": 1,
        "report_id": report_id,
        "status": overall_status,
        "subject": { "kind": req.subject_kind, "id": req.subject_id },
        "boundary": REPORT_BOUNDARY_CURRENT_SNAPSHOT,
        "as_of_cursor": { "stream_id": daemon.stream_id, "sequence": as_of_sequence },
        "access_policy_revision": access_policy_revision,
        "sections": section_map,
        "missing_sources": missing_sources,
    });

    let rendered_bytes = render_report_payload_bytes(
        report_id,
        req,
        overall_status,
        daemon.stream_id,
        as_of_sequence,
        (obs_count, claim_count, judgment_count),
        &section_map,
        &payload_value,
    )?;

    // Fixer les pièces visibles à la capture, sans déduire leur arrivée
    // de l’heure d’observation communiquée par le producteur.
    let source_evidence_ids_json: String = conn.query_row(
        "SELECT json_group_array(e.evidence_id ORDER BY e.evidence_id)
           FROM evidence e
           LEFT JOIN workflow_runs wr ON wr.run_id = e.run_id
           LEFT JOIN missions wm ON wm.mission_id = wr.mission_id
           LEFT JOIN actions a ON a.action_id = e.action_id
           LEFT JOIN workflow_runs awr ON awr.run_id = a.run_id
           LEFT JOIN missions awm ON awm.mission_id = awr.mission_id
          WHERE (?1 IS NULL OR COALESCE(wm.project_id, a.project_id, awm.project_id) = ?1)
            AND (
                (?2 IN ('run', 'automation') AND COALESCE(e.run_id, a.run_id) = ?3)
                OR (?2 = 'mission' AND COALESCE(wr.mission_id, awr.mission_id) = ?3)
                OR (?2 = 'goal' AND COALESCE(wm.goal_id, awm.goal_id) = ?3)
                OR (?2 = 'project' AND COALESCE(wm.project_id, a.project_id, awm.project_id) = ?3)
                OR (?2 = 'action' AND e.action_id = ?3)
                OR (?2 IN ('global', 'daemon'))
                OR (?2 NOT IN ('run', 'automation', 'mission', 'goal', 'project', 'action', 'global', 'daemon')
                    AND a.subject_kind = ?2 AND a.subject_id = ?3)
            )",
        params![proj, req.subject_kind, req.subject_id],
        |r| r.get(0),
    )?;
    Ok(CapturedReportData {
        as_of_stream_id: daemon.stream_id,
        as_of_sequence,
        access_policy_revision,
        missing_sources,
        source_evidence_ids_json,
        rendered_bytes,
    })
}

fn build_report_sections_conn(
    conn: &Connection,
    proj: Option<&str>,
    req: &CreateReportSnapshotRequest,
    as_of_sequence: Sequence,
    counts: (i64, i64, i64),
    uncertainties: (i64, i64),
    missing_sources: &[MissingSourceEntry],
) -> Result<(serde_json::Map<String, Value>, bool), StoreError> {
    let (obs_count, claim_count, judgment_count) = counts;
    let (blocking_alerts, unknown_actions_count) = uncertainties;
    // Le nombre total de lacunes est indépendant de la taille de l’extrait.
    let missing_total: i64 = conn.query_row(
        &format!(
            "SELECT COUNT(*) {EVIDENCE_SCOPE_JOIN_AND_WHERE} AND e.availability != 'available'"
        ),
        params![proj, req.subject_kind, req.subject_id],
        |r| r.get(0),
    )?;
    let mut section_map = serde_json::Map::new();
    let mut all_sections_complete = true;
    for section in &req.sections {
        let val = match section.as_str() {
            "evidence" => json!({
                "status": if missing_sources.is_empty() { "complete" } else { "partial" },
                "observations_count": obs_count,
                "claims_count": claim_count,
                "judgments_count": judgment_count,
                "missing_count": missing_total,
            }),
            "uncertainties" => json!({
                "status": "complete",
                "blocking_alerts_count": blocking_alerts,
                "unknown_actions_count": unknown_actions_count,
                "missing_sources_count": missing_total,
            }),
            "outcome" => compute_outcome_section_conn(conn, proj, req)?,
            "deliverables" => compute_deliverables_section_conn(conn, proj, req)?,
            "discovery" => compute_discovery_section_conn(conn, proj, req)?,
            "costs" => compute_costs_section_conn(conn, proj, req)?,
            _ => json!({
                "section": section,
                "status": "partial",
                "reason": "uncomputed_section",
                "captured_at_sequence": as_of_sequence,
            }),
        };
        if val.get("status").and_then(Value::as_str) != Some("complete") {
            all_sections_complete = false;
        }
        section_map.insert(section.clone(), val);
    }
    Ok((section_map, all_sections_complete))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Rendu JSON/Markdown/HTML isolé depuis le snapshot capturé"
)]
fn render_report_payload_bytes(
    report_id: Uuid,
    req: &CreateReportSnapshotRequest,
    overall_status: &str,
    stream_id: unleash_domain::StreamId,
    as_of_sequence: Sequence,
    counts: (i64, i64, i64),
    section_map: &serde_json::Map<String, Value>,
    payload_value: &Value,
) -> Result<Vec<u8>, StoreError> {
    let (obs_count, claim_count, judgment_count) = counts;
    match req.format {
        ReportFormat::Json => Ok(unleash_protocol::canonicalize_to_vec(payload_value)?),
        ReportFormat::Markdown => {
            let mut md = format!(
                "# Rapport {report_id}\n\n- Statut : `{overall_status}`\n- Sujet : `{}` `{}`\n- Stream : `{stream_id}` @ `{}`\n- Observations : {obs_count}\n- Claims : {claim_count}\n- Jugements : {judgment_count}\n",
                req.subject_kind,
                req.subject_id,
                as_of_sequence.as_u64()
            );
            for sec in &req.sections {
                let sec_pretty = section_map
                    .get(sec)
                    .map(|v| serde_json::to_string_pretty(v).unwrap_or_default())
                    .unwrap_or_default();
                let _ = write!(md, "\n## {sec}\n\n```json\n{sec_pretty}\n```\n");
            }
            Ok(md.into_bytes())
        }
        ReportFormat::Html => {
            let mut html = format!(
                "<!doctype html><html><body><h1>Rapport {report_id}</h1><p>status={overall_status}</p><p>{}:{}</p><p>seq={}</p>",
                escape_html(&req.subject_kind),
                escape_html(&req.subject_id),
                as_of_sequence.as_u64()
            );
            for sec in &req.sections {
                let sec_pretty = section_map
                    .get(sec)
                    .map(|v| serde_json::to_string_pretty(v).unwrap_or_default())
                    .unwrap_or_default();
                let _ = write!(
                    html,
                    "<h2>{}</h2><pre>{}</pre>",
                    escape_html(sec),
                    escape_html(&sec_pretty)
                );
            }
            html.push_str("</body></html>");
            Ok(html.into_bytes())
        }
    }
}

fn resolve_report_data_workspace_id_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    subject_kind: &str,
    subject_id: &str,
) -> Result<Option<String>, StoreError> {
    if matches!(subject_kind, "run" | "workflow_run") {
        let from_run: Option<String> = tx
            .query_row(
                "SELECT data_workspace_id FROM workflow_runs WHERE run_id = ?1",
                [subject_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        return Ok(from_run.or_else(|| config.data_workspace_id.clone()));
    }
    Ok(config.data_workspace_id.clone())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Insertion atomique de report_snapshots reliant CAS stagé, watermark vérifié et reçu de commande"
)]
fn tx_insert_report_snapshot(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    req: &CreateReportSnapshotRequest,
    report_id: Uuid,
    staged: &StagedCasObject,
    captured: &CapturedReportData,
    command_digest: Sha256Digest,
) -> Result<Option<ReportSnapshotResult>, StoreError> {
    if let Some(receipt) = check_command_replay_tx(
        tx,
        &req.actor_id,
        req.command_id,
        req.authority_generation,
        command_digest,
    )? {
        let id = parse_prefixed_uuid(receipt.result_ref.as_deref(), "report:")?;
        let report = read_report_record_conn(tx, id)?;
        return Ok(Some(ReportSnapshotResult {
            receipt,
            report,
            replayed: true,
        }));
    }

    let _ = require_active_principal_tx(tx, &req.created_by_principal_id)?;

    // Vérifie la cohérence exacte entre le snapshot capturé et le watermark writer courant.
    let daemon = read_daemon_state_conn(tx)?;
    let current_max_seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
        [daemon.stream_id.to_string()],
        |r| r.get(0),
    )?;
    if daemon.stream_id != captured.as_of_stream_id
        || Sequence::new(u64::try_from(current_max_seq).unwrap_or(0)) != captured.as_of_sequence
    {
        return Ok(None);
    }

    let content_hash = publish_staged_cas_tx(tx, config, now_ms, staged)?;

    let committed = commit_event_and_receipt_tx(
        tx,
        config,
        now_ms,
        command_digest,
        TxCommandMeta {
            actor_id: &req.actor_id,
            command_id: req.command_id,
            request_id: req.request_id,
            authority_generation: req.authority_generation,
            command_type: "CreateReportSnapshot",
            aggregate_type: "report_snapshot",
            aggregate_id: report_id,
            project_id: req.project_id,
            new_revision: Revision::new(1),
            event_type: "ReportSnapshotCreated",
            event_payload: json!({
                "report_id": report_id,
                "subject_kind": req.subject_kind,
                "subject_id": req.subject_id,
                "as_of_stream_id": captured.as_of_stream_id,
                "as_of_sequence": captured.as_of_sequence,
                "content_hash": content_hash.as_prefixed_str(),
                "format": req.format.as_str(),
            }),
            sensitivity: Sensitivity::Project,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(format!("report:{report_id}")),
        },
    )?;

    let report_workspace_id =
        resolve_report_data_workspace_id_tx(tx, config, &req.subject_kind, &req.subject_id)?;

    tx.execute(
        "INSERT INTO report_snapshots(
            report_id, project_id, subject_kind, subject_id, schema_version,
            boundary, as_of_stream_id, as_of_sequence, access_policy_revision,
            format, sections_json, missing_sources_json, content_hash,
            created_by_principal_id, command_receipt_id, created_at_ms, data_workspace_id,
            source_evidence_ids_json
         ) VALUES(?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![
            report_id.to_string(),
            req.project_id.map(|id| id.to_string()),
            req.subject_kind,
            req.subject_id,
            REPORT_BOUNDARY_CURRENT_SNAPSHOT,
            captured.as_of_stream_id.to_string(),
            i64::try_from(captured.as_of_sequence.as_u64()).unwrap_or(i64::MAX),
            i64::try_from(captured.access_policy_revision.as_u64()).unwrap_or(i64::MAX),
            req.format.as_str(),
            serde_json::to_string(&req.sections)?,
            serde_json::to_string(&captured.missing_sources)?,
            content_hash.as_prefixed_str(),
            req.created_by_principal_id,
            committed.receipt.receipt_id.to_string(),
            now_ms.as_i64(),
            report_workspace_id,
            captured.source_evidence_ids_json,
        ],
    )?;

    let report = read_report_record_conn(tx, report_id)?;
    Ok(Some(ReportSnapshotResult {
        receipt: committed.receipt,
        report,
        replayed: false,
    }))
}

fn read_export_bundle_source_conn(
    conn: &Connection,
    config: &StoreConfig,
    target: &ExportBundleTarget,
) -> Result<
    (
        Value,
        Sha256Digest,
        Option<Vec<u8>>,
        Vec<MissingSourceEntry>,
    ),
    StoreError,
> {
    match target {
        ExportBundleTarget::RegistryVersion(version_id) => {
            let row: Option<(String, String, String, String, i64, String, String)> = conn
                .query_row(
                    "SELECT entry_kind, scope_kind, scope_owner_key, entry_id, version, content_hash, publication_state
                       FROM registry_versions
                      WHERE registry_version_id = ?1",
                    [version_id.as_str()],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                        ))
                    },
                )
                .optional()?;
            let Some((entry_kind, scope_kind, scope_owner_key, entry_id, version, hash_str, state)) =
                row
            else {
                return Err(StoreError::NotFound(format!(
                    "registry_version '{version_id}' introuvable"
                )));
            };
            let content_hash: Sha256Digest = hash_str.parse()?;
            let bytes = read_verified_object_bytes_conn(conn, config, content_hash).ok();
            let meta = json!({
                "kind": "registry_version",
                "registry_version_id": version_id,
                "entry_kind": entry_kind,
                "scope_kind": scope_kind,
                "scope_owner_key": scope_owner_key,
                "entry_id": entry_id,
                "version": version,
                "publication_state": state,
                "content_hash": content_hash.as_prefixed_str(),
            });
            Ok((meta, content_hash, bytes, Vec::new()))
        }
        ExportBundleTarget::WorkflowVersion(version_id) => {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT visibility, content_hash FROM workflow_versions WHERE workflow_version_id = ?1",
                    [version_id.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((visibility, hash_str)) = row else {
                return Err(StoreError::NotFound(format!(
                    "workflow_version '{version_id}' introuvable"
                )));
            };
            let content_hash: Sha256Digest = hash_str.parse()?;
            let bytes = read_verified_object_bytes_conn(conn, config, content_hash).ok();
            let meta = json!({
                "kind": "workflow_version",
                "workflow_version_id": version_id,
                "visibility": visibility,
                "content_hash": content_hash.as_prefixed_str(),
            });
            Ok((meta, content_hash, bytes, Vec::new()))
        }
    }
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn is_sensitive_key(key: &str) -> bool {
    const PATTERNS: [&str; 21] = [
        "secret",
        "token",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "api-key",
        "authorization",
        "credential",
        "private_key",
        "private-key",
        "access_key",
        "access-key",
        "code_verifier",
        "code-verifier",
        "auth_code",
        "auth-code",
        "signing_key",
        "signing-key",
        "bearer",
        "cookie",
    ];
    let lower = key.to_ascii_lowercase();
    PATTERNS.iter().any(|pat| lower.contains(pat))
}

fn redact_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(begin_pos) = rest.find("-----BEGIN ") {
        let Some(head_tail) = rest.get(begin_pos..) else {
            break;
        };
        let Some(header_end) = head_tail.find("-----").and_then(|_| {
            head_tail
                .get(11..)
                .and_then(|after_begin| after_begin.find("-----"))
                .map(|idx| 11 + idx + 5)
        }) else {
            out.push_str(rest);
            return out;
        };
        let header = head_tail.get(..header_end).unwrap_or("");
        if !header.to_ascii_uppercase().contains("PRIVATE KEY") {
            let step = begin_pos + header_end;
            out.push_str(rest.get(..step).unwrap_or(""));
            rest = rest.get(step..).unwrap_or("");
            continue;
        }
        out.push_str(rest.get(..begin_pos).unwrap_or(""));
        out.push_str("[REDACTED_PRIVATE_KEY]");
        let after_header = head_tail.get(header_end..).unwrap_or("");
        if let Some(end_marker) = after_header.find("-----END ") {
            let after_end_marker = after_header.get(end_marker + 9..).unwrap_or("");
            if let Some(close_dashes) = after_end_marker.find("-----") {
                rest = after_end_marker.get(close_dashes + 5..).unwrap_or("");
                continue;
            }
        }
        return out;
    }
    out.push_str(rest);
    out
}

fn redact_url_credentials(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_pos) = rest.find("://") {
        let after_scheme = scheme_pos + 3;
        out.push_str(rest.get(..after_scheme).unwrap_or(""));
        rest = rest.get(after_scheme..).unwrap_or("");
        let authority_end = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')' | '>' | ',' | ';')
            })
            .unwrap_or(rest.len());
        let authority = rest.get(..authority_end).unwrap_or("");
        if let Some(at_pos) = authority.rfind('@')
            && authority.get(..at_pos).is_some_and(|u| !u.is_empty())
            && authority.get(at_pos + 1..).is_some_and(|h| !h.is_empty())
        {
            out.push_str("[REDACTED]@");
            out.push_str(authority.get(at_pos + 1..).unwrap_or(""));
            rest = rest.get(authority_end..).unwrap_or("");
        }
    }
    out.push_str(rest);
    out
}

const fn is_secret_token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '+' | '/' | '=')
}

fn starts_with_sensitive_kv_assignment(slice: &str) -> bool {
    let key_len = slice
        .char_indices()
        .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(*c, '_' | '-'))
        .last()
        .map_or(0, |(idx, c)| idx + c.len_utf8());
    key_len > 0
        && slice.get(key_len..key_len + 1) == Some("=")
        && slice.get(..key_len).is_some_and(is_sensitive_kv_key)
}

fn redact_prefixed_tokens(input: &str) -> String {
    const PREFIXES: [&str; 16] = [
        "sk-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "AKIA",
        "xoxb-",
        "xoxp-",
        "glpat-",
        "secret_",
        "ntn_",
        "ya29.",
        "AIza",
        "eyJ",
    ];
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(slice) = input.get(i..) {
        if slice.is_empty() {
            break;
        }
        // `Bearer <token>` (insensible à la casse)
        if slice.len() >= 7
            && slice
                .get(..7)
                .is_some_and(|h| h.eq_ignore_ascii_case("bearer "))
        {
            let after = slice.get(7..).unwrap_or("");
            let tok_len = after
                .char_indices()
                .take_while(|(_, c)| is_secret_token_char(*c))
                .last()
                .map_or(0, |(idx, c)| idx + c.len_utf8());
            if tok_len >= 4 {
                out.push_str("Bearer [REDACTED]");
                i += 7 + tok_len;
                continue;
            }
        }
        // `Basic <token>` (insensible à la casse)
        if slice.len() >= 6
            && slice
                .get(..6)
                .is_some_and(|h| h.eq_ignore_ascii_case("basic "))
        {
            let after = slice.get(6..).unwrap_or("");
            let tok_len = after
                .char_indices()
                .take_while(|(_, c)| is_secret_token_char(*c))
                .last()
                .map_or(0, |(idx, c)| idx + c.len_utf8());
            if tok_len >= 6 {
                out.push_str("Basic [REDACTED]");
                i += 6 + tok_len;
                continue;
            }
        }
        if let Some(prefix) = PREFIXES.iter().find(|p| slice.starts_with(*p)) {
            let prev_ok = i == 0
                || input
                    .get(..i)
                    .and_then(|head| head.chars().next_back())
                    .is_none_or(|c| !c.is_ascii_alphanumeric());
            if prev_ok && !starts_with_sensitive_kv_assignment(slice) {
                let after = slice.get(prefix.len()..).unwrap_or("");
                let tok_len = after
                    .char_indices()
                    .take_while(|(_, c)| is_secret_token_char(*c))
                    .last()
                    .map_or(0, |(idx, c)| idx + c.len_utf8());
                let min_len = if *prefix == "eyJ" { 16 } else { 4 };
                if tok_len >= min_len {
                    out.push_str("[REDACTED]");
                    i += prefix.len() + tok_len;
                    continue;
                }
            }
        }
        if let Some(ch) = slice.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn is_sensitive_kv_key(key: &str) -> bool {
    let norm = key.to_ascii_lowercase().replace('-', "_");
    matches!(
        norm.as_str(),
        "api_key"
            | "apikey"
            | "token"
            | "secret"
            | "password"
            | "passwd"
            | "authorization"
            | "credential"
            | "credentials"
            | "bearer"
            | "cookie"
            | "code_verifier"
            | "auth_code"
    ) || [
        "_token",
        "_secret",
        "_password",
        "_passwd",
        "_api_key",
        "_apikey",
        "_key",
        "_credential",
        "_credentials",
    ]
    .iter()
    .any(|suffix| norm.ends_with(suffix))
}

fn redact_inline_kv_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(slice) = input.get(i..) {
        if slice.is_empty() {
            break;
        }
        let prev_ok = i == 0
            || input
                .get(..i)
                .and_then(|head| head.chars().next_back())
                .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
        if prev_ok {
            let key_len = slice
                .char_indices()
                .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(*c, '_' | '-'))
                .last()
                .map_or(0, |(idx, c)| idx + c.len_utf8());
            if key_len > 0
                && slice.get(key_len..key_len + 1) == Some("=")
                && let Some(key) = slice.get(..key_len)
                && is_sensitive_kv_key(key)
            {
                let after = slice.get(key_len + 1..).unwrap_or("");
                out.push_str(key);
                out.push('=');
                if let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'')
                    && let Some(after_q) = after.get(1..)
                    && let Some(end_q) = after_q.find(quote)
                    && !after_q
                        .get(..end_q)
                        .is_some_and(|s| s.contains('\n') || s.contains('\r'))
                {
                    out.push(quote);
                    out.push_str("[REDACTED]");
                    out.push(quote);
                    i += key_len + 1 + 1 + end_q + 1;
                    continue;
                }
                let val_len = after
                    .char_indices()
                    .take_while(|(_, c)| {
                        !c.is_whitespace() && !matches!(*c, '&' | ';' | '"' | '\'' | ',' | ')')
                    })
                    .last()
                    .map_or(0, |(idx, c)| idx + c.len_utf8());
                out.push_str("[REDACTED]");
                i += key_len + 1 + val_len;
                continue;
            }
        }
        if let Some(ch) = slice.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn redact_secrets_in_text(input: &str) -> String {
    let step1 = redact_pem_blocks(input);
    let step2 = redact_url_credentials(&step1);
    let step3 = redact_prefixed_tokens(&step2);
    redact_inline_kv_secrets(&step3)
}

fn redact_secrets_in_json(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive_key(&k) {
                    out.insert(k, Value::String("[REDACTED]".to_owned()));
                } else {
                    out.insert(k, redact_secrets_in_json(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().map(redact_secrets_in_json).collect())
        }
        Value::String(s) => Value::String(redact_secrets_in_text(&s)),
        other => other,
    }
}

fn redact_and_convert_report_bytes(
    report: &ReportSnapshotRecord,
    raw_bytes: &[u8],
    target_format: ReportFormat,
) -> Result<Vec<u8>, StoreError> {
    if let Ok(parsed) = serde_json::from_slice::<Value>(raw_bytes) {
        let redacted_val = redact_secrets_in_json(parsed);
        return match target_format {
            ReportFormat::Json => Ok(unleash_protocol::canonicalize_to_vec(&redacted_val)?),
            ReportFormat::Markdown => {
                let pretty = serde_json::to_string_pretty(&redacted_val)?;
                let mut md = format!(
                    "# Rapport {}\n\n- Sujet : `{}` `{}`\n- Stream : `{}` @ `{}`\n",
                    report.report_id,
                    redact_secrets_in_text(&report.subject_kind),
                    redact_secrets_in_text(&report.subject_id),
                    report.as_of_stream_id,
                    report.as_of_sequence.as_u64(),
                );
                let _ = write!(md, "\n```json\n{pretty}\n```\n");
                Ok(md.into_bytes())
            }
            ReportFormat::Html => {
                let pretty = serde_json::to_string_pretty(&redacted_val)?;
                let html = format!(
                    "<!doctype html><html><body><h1>Rapport {}</h1><p>{}:{}</p><p>seq={}</p><pre>{}</pre></body></html>",
                    report.report_id,
                    escape_html(&redact_secrets_in_text(&report.subject_kind)),
                    escape_html(&redact_secrets_in_text(&report.subject_id)),
                    report.as_of_sequence.as_u64(),
                    escape_html(&pretty),
                );
                Ok(html.into_bytes())
            }
        };
    }

    let redacted_text = redact_secrets_in_text(&String::from_utf8_lossy(raw_bytes));
    match target_format {
        ReportFormat::Json => Ok(unleash_protocol::canonicalize_to_vec(&json!({
            "report_id": report.report_id,
            "source_format": report.format.as_str(),
            "subject_kind": redact_secrets_in_text(&report.subject_kind),
            "subject_id": redact_secrets_in_text(&report.subject_id),
            "as_of_stream_id": report.as_of_stream_id,
            "as_of_sequence": report.as_of_sequence,
            "body": redacted_text,
        }))?),
        ReportFormat::Markdown => Ok(redacted_text.into_bytes()),
        ReportFormat::Html => {
            if report.format == ReportFormat::Html {
                Ok(redacted_text.into_bytes())
            } else {
                let html = format!(
                    "<!doctype html><html><body><h1>Rapport {}</h1><p>{}:{}</p><pre>{}</pre></body></html>",
                    report.report_id,
                    escape_html(&redact_secrets_in_text(&report.subject_kind)),
                    escape_html(&redact_secrets_in_text(&report.subject_id)),
                    escape_html(&redacted_text),
                );
                Ok(html.into_bytes())
            }
        }
    }
}

fn read_report_record_conn(
    conn: &Connection,
    report_id: Uuid,
) -> Result<ReportSnapshotRecord, StoreError> {
    let row = conn
        .query_row(
            "SELECT report_id, project_id, subject_kind, subject_id, schema_version,
                    boundary, as_of_stream_id, as_of_sequence, access_policy_revision,
                    format, sections_json, missing_sources_json, content_hash,
                    created_by_principal_id, command_receipt_id, created_at_ms, data_workspace_id
               FROM report_snapshots
              WHERE report_id = ?1",
            [report_id.to_string()],
            map_report_row,
        )
        .optional()?;
    match row {
        Some(Ok(rec)) => Ok(rec),
        Some(Err(err)) => Err(err),
        None => Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::HistoryUnavailable),
            message: format!("rapport scellé {report_id} absent ou purgé"),
        }),
    }
}

fn read_report_detail_conn(
    conn: &Connection,
    config: &StoreConfig,
    report_id: Uuid,
) -> Result<ReportSnapshotDetail, StoreError> {
    let report = read_report_record_conn(conn, report_id)?;
    let mut missing_sources = report.missing_sources.clone();
    let mut query = conn.prepare(
        "SELECT source.value, COALESCE(e.availability, 'missing')
         FROM report_snapshots s, json_each(s.source_evidence_ids_json) source
         LEFT JOIN evidence e ON e.evidence_id = source.value
         WHERE s.report_id = ?1 AND COALESCE(e.availability, 'missing') != 'available'
         ORDER BY source.value",
    )?;
    let unavailable = query.query_map([report_id.to_string()], |row| {
        Ok(MissingSourceEntry {
            kind: "evidence".to_owned(),
            reference: row.get(0)?,
            reason: row.get(1)?,
        })
    })?;
    let recorded: BTreeSet<_> = report
        .missing_sources
        .iter()
        .map(|entry| entry.reference.as_str())
        .collect();
    for row in unavailable {
        let entry = row?;
        if !recorded.contains(entry.reference.as_str()) {
            missing_sources.push(entry);
        }
    }
    let (content_available, content_utf8) =
        if let Ok(bytes) = read_verified_object_bytes_conn(conn, config, report.content_hash) {
            (true, Some(String::from_utf8_lossy(&bytes).into_owned()))
        } else {
            missing_sources.push(MissingSourceEntry {
                kind: "report_content".to_owned(),
                reference: report.content_hash.as_prefixed_str(),
                reason: "purged_or_unavailable".to_owned(),
            });
            (false, None)
        };
    Ok(ReportSnapshotDetail {
        report,
        content_available,
        content_utf8,
        missing_sources,
    })
}

fn list_reports_conn(
    conn: &Connection,
    query: &ListReportsQuery,
) -> Result<ReportPage, StoreError> {
    let limit = bounded_limit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    let offset = i64::from(query.offset.unwrap_or(0));
    let proj = query.project_id.map(|id| id.to_string());
    let fmt = query.format.map(ReportFormat::as_str);

    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM report_snapshots
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR subject_kind = ?2)
            AND (?3 IS NULL OR subject_id = ?3)
            AND (?4 IS NULL OR format = ?4)",
        params![proj, query.subject_kind, query.subject_id, fmt],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT report_id, project_id, subject_kind, subject_id, schema_version,
                boundary, as_of_stream_id, as_of_sequence, access_policy_revision,
                format, sections_json, missing_sources_json, content_hash,
                created_by_principal_id, command_receipt_id, created_at_ms, data_workspace_id
           FROM report_snapshots
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR subject_kind = ?2)
            AND (?3 IS NULL OR subject_id = ?3)
            AND (?4 IS NULL OR format = ?4)
          ORDER BY created_at_ms DESC, report_id ASC
          LIMIT ?5 OFFSET ?6",
    )?;
    let items = stmt
        .query_map(
            params![
                proj,
                query.subject_kind,
                query.subject_id,
                fmt,
                limit,
                offset
            ],
            map_report_row,
        )?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let next_offset = compute_next_offset(offset, items.len(), total);
    Ok(ReportPage {
        items,
        total: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

// Relire les blocs de données émis par render_report_payload_bytes.
fn comparison_document(detail: &ReportSnapshotDetail) -> Option<Value> {
    let source = detail.content_utf8.as_deref()?;
    if detail.report.format == ReportFormat::Json {
        return serde_json::from_str(source).ok();
    }
    let html = detail.report.format == ReportFormat::Html;
    let decode_html = |s: &str| {
        s.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&amp;", "&")
    };
    let mut sections = serde_json::Map::new();
    for name in &detail.report.sections {
        let data = if html {
            let prefix = format!("<h2>{}</h2><pre>", escape_html(name));
            let (_, rest) = source.split_once(&prefix)?;
            decode_html(rest.split_once("</pre>")?.0)
        } else {
            let prefix = format!("\n## {name}\n\n```json\n");
            let (_, rest) = source.split_once(&prefix)?;
            rest.split_once("\n```\n")?.0.to_owned()
        };
        sections.insert(name.clone(), serde_json::from_str(&data).ok()?);
    }
    Some(json!({ "sections": sections }))
}

fn compare_reports_conn(
    conn: &Connection,
    config: &StoreConfig,
    left_id: Uuid,
    right_id: Uuid,
) -> Result<ReportComparison, StoreError> {
    let left = read_report_detail_conn(conn, config, left_id)?;
    let right = read_report_detail_conn(conn, config, right_id)?;

    let left_json = comparison_document(&left);
    let right_json = comparison_document(&right);

    let mut all_sections = BTreeSet::new();
    for s in &left.report.sections {
        all_sections.insert(s.clone());
    }
    for s in &right.report.sections {
        all_sections.insert(s.clone());
    }

    let mut section_diffs = Vec::with_capacity(all_sections.len());
    for sec in all_sections {
        let l_val = left_json
            .as_ref()
            .and_then(|v| v.get("sections"))
            .and_then(|s| s.get(&sec));
        let r_val = right_json
            .as_ref()
            .and_then(|v| v.get("sections"))
            .and_then(|s| s.get(&sec));
        let l_digest = l_val.map(canonical_sha256).transpose()?;
        let r_digest = r_val.map(canonical_sha256).transpose()?;
        let status = match (l_digest, r_digest) {
            (None, _) if left.report.sections.contains(&sec) => "unavailable",
            (_, None) if right.report.sections.contains(&sec) => "unavailable",
            (Some(a), Some(b)) if a == b => "unchanged",
            (Some(_), Some(_)) => "modified",
            (None, Some(_)) => "added",
            (Some(_), None) => "removed",
            (None, None) => "unavailable",
        };
        section_diffs.push(ReportSectionDiff {
            section: sec,
            status: status.to_owned(),
            left_digest: l_digest,
            right_digest: r_digest,
        });
    }

    let mut missing_sources = left.missing_sources;
    missing_sources.extend(right.missing_sources);

    Ok(ReportComparison {
        left_report_id: left_id,
        right_report_id: right_id,
        content_equal: left.report.content_hash == right.report.content_hash,
        left_as_of_sequence: left.report.as_of_sequence,
        right_as_of_sequence: right.report.as_of_sequence,
        section_diffs,
        missing_sources,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Synthèse en snapshot unique des runs, invocations, missions, alertes et événements"
)]
fn read_activity_snapshot_conn(
    conn: &Connection,
    query: &ActivitySnapshotQuery,
) -> Result<ActivitySnapshot, StoreError> {
    let proj = query.project_id.map(|id| id.to_string());
    let events_limit = bounded_limit(query.recent_events_limit, 25, MAX_PAGE_LIMIT);

    let runs_by_state = count_by_state(
        conn,
        "SELECT r.state, COUNT(*)
           FROM workflow_runs r
           JOIN missions m ON m.mission_id = r.mission_id
          WHERE (?1 IS NULL OR m.project_id = ?1)
          GROUP BY r.state",
        proj.as_deref(),
    )?;

    let mut run_stmt = conn.prepare(
        "SELECT r.run_id, r.mission_id, r.workflow_version_id, r.state, r.started_at_ms
           FROM workflow_runs r
           JOIN missions m ON m.mission_id = r.mission_id
          WHERE (?1 IS NULL OR m.project_id = ?1)
            AND r.state NOT IN ('succeeded', 'failed', 'cancelled')
          ORDER BY r.started_at_ms DESC, r.run_id ASC
          LIMIT 50",
    )?;
    let active_runs = run_stmt
        .query_map(params![proj], |r| {
            let run_id_str: String = r.get(0)?;
            let mission_id: String = r.get(1)?;
            let wf_ver: String = r.get(2)?;
            let state: String = r.get(3)?;
            let started: i64 = r.get(4)?;
            Ok((run_id_str, mission_id, wf_ver, state, started))
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|(rid, mid, wv, state, started)| {
            Ok(ActivityRunSummary {
                run_id: rid.parse()?,
                mission_id: mid,
                workflow_version_id: wv,
                state,
                started_at_ms: TimestampMs::new(started),
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;

    let invocations_by_state = count_by_state(
        conn,
        "SELECT i.state, COUNT(*)
           FROM invocations i
           JOIN agents a ON a.agent_id = i.agent_id
          WHERE (?1 IS NULL OR a.project_id = ?1)
          GROUP BY i.state",
        proj.as_deref(),
    )?;

    let mut inv_stmt = conn.prepare(
        "SELECT i.invocation_id, i.agent_id, i.state, i.wait_reason, i.created_at_ms
           FROM invocations i
           JOIN agents a ON a.agent_id = i.agent_id
          WHERE (?1 IS NULL OR a.project_id = ?1)
            AND i.state NOT IN ('completed', 'failed', 'cancelled')
          ORDER BY i.created_at_ms DESC, i.invocation_id ASC
          LIMIT 50",
    )?;
    let active_invocations = inv_stmt
        .query_map(params![proj], |r| {
            Ok(ActivityInvocationSummary {
                invocation_id: r.get(0)?,
                agent_id: r.get(1)?,
                state: r.get(2)?,
                wait_reason: r.get(3)?,
                created_at_ms: TimestampMs::new(r.get(4)?),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let missions_by_state = count_by_state(
        conn,
        "SELECT state, COUNT(*) FROM missions
          WHERE (?1 IS NULL OR project_id = ?1)
          GROUP BY state",
        proj.as_deref(),
    )?;

    let mut miss_stmt = conn.prepare(
        "SELECT mission_id, project_id, state, revision
           FROM missions
          WHERE (?1 IS NULL OR project_id = ?1)
            AND state NOT IN ('succeeded', 'failed', 'cancelled')
          ORDER BY mission_id ASC
          LIMIT 50",
    )?;
    let active_missions = miss_stmt
        .query_map(params![proj], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|(mid, pid, state, rev)| {
            Ok(ActivityMissionSummary {
                mission_id: mid,
                project_id: pid.parse()?,
                state,
                revision: Revision::new(u64::try_from(rev).unwrap_or(0)),
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;

    let active_alerts_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM alerts
          WHERE state = 'active' AND (?1 IS NULL OR project_id = ?1)",
        params![proj],
        |r| r.get(0),
    )?;
    let blocking_alerts_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM alerts
          WHERE state = 'active' AND blocking = 1 AND (?1 IS NULL OR project_id = ?1)",
        params![proj],
        |r| r.get(0),
    )?;
    let mut alert_stmt = conn.prepare(
        "SELECT alert_id, kind, severity, blocking, title, created_at_ms
           FROM alerts
          WHERE state = 'active' AND (?1 IS NULL OR project_id = ?1)
          ORDER BY blocking DESC, created_at_ms DESC, alert_id ASC
          LIMIT 50",
    )?;
    let active_alerts = alert_stmt
        .query_map(params![proj], |r| {
            Ok(ActivityAlertSummary {
                alert_id: r.get(0)?,
                kind: r.get(1)?,
                severity: r.get(2)?,
                blocking: r.get::<_, i64>(3)? != 0,
                title: r.get(4)?,
                created_at_ms: TimestampMs::new(r.get(5)?),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut ev_stmt = conn.prepare(
        "SELECT sequence, event_id, stream_id, aggregate_type, aggregate_id,
                aggregate_revision, event_type, project_id, actor_id,
                occurred_at_ms, recorded_at_ms, payload_state, payload_json,
                causation_kind, causation_id, correlation_id
           FROM events
          WHERE (?1 IS NULL OR project_id = ?1)
          ORDER BY sequence DESC
          LIMIT ?2",
    )?;
    let recent_events = ev_stmt
        .query_map(params![proj, events_limit], map_event_row)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ActivitySnapshot {
        runs_by_state,
        active_runs,
        invocations_by_state,
        active_invocations,
        missions_by_state,
        active_missions,
        active_alerts_count: u64::try_from(active_alerts_count).unwrap_or(0),
        blocking_alerts_count: u64::try_from(blocking_alerts_count).unwrap_or(0),
        active_alerts,
        recent_events,
    })
}

fn count_by_state(
    conn: &Connection,
    sql: &str,
    project_id: Option<&str>,
) -> Result<BTreeMap<String, u64>, StoreError> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map(params![project_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut map = BTreeMap::new();
    for (state, count) in rows {
        map.insert(state, u64::try_from(count).unwrap_or(0));
    }
    Ok(map)
}

fn read_evidence_conn(
    conn: &Connection,
    query: &ReadEvidenceQuery,
) -> Result<EvidenceReadPage, StoreError> {
    let limit = bounded_limit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    let offset = i64::from(query.offset.unwrap_or(0));
    let ev_id = query.evidence_id.map(|id| id.to_string());
    let run_id = query.run_id.map(|id| id.to_string());
    let action_id = query.action_id.map(|id| id.to_string());
    let kind = query.kind.map(EvidenceKind::as_str);

    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM evidence
          WHERE (?1 IS NULL OR evidence_id = ?1)
            AND (?2 IS NULL OR run_id = ?2)
            AND (?3 IS NULL OR action_id = ?3)
            AND (?4 IS NULL OR kind = ?4)
            AND (?5 IS NULL OR availability = ?5)",
        params![ev_id, run_id, action_id, kind, query.availability],
        |r| r.get(0),
    )?;
    if query.evidence_id.is_some() && total == 0 {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceMissing),
            message: format!("preuve {:?} introuvable", query.evidence_id),
        });
    }

    let mut stmt = conn.prepare(
        "SELECT e.evidence_id, e.kind, e.action_id, e.run_id, e.snapshot_ref,
                e.object_hash, e.producer_id, e.observed_at_ms, e.schema_version,
                e.supersedes_id, e.availability, o.state, o.byte_length, o.media_type
           FROM evidence e
           LEFT JOIN object_records o ON o.object_hash = e.object_hash
          WHERE (?1 IS NULL OR e.evidence_id = ?1)
            AND (?2 IS NULL OR e.run_id = ?2)
            AND (?3 IS NULL OR e.action_id = ?3)
            AND (?4 IS NULL OR e.kind = ?4)
            AND (?5 IS NULL OR e.availability = ?5)
          ORDER BY e.observed_at_ms DESC, e.evidence_id ASC
          LIMIT ?6 OFFSET ?7",
    )?;
    let rows = stmt
        .query_map(
            params![
                ev_id,
                run_id,
                action_id,
                kind,
                query.availability,
                limit,
                offset
            ],
            map_evidence_row,
        )?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;

    let page_len = rows.len();
    let mut observations = Vec::new();
    let mut claims = Vec::new();
    let mut judgments = Vec::new();
    for item in rows {
        match item.kind {
            EvidenceKind::Observation => observations.push(item),
            EvidenceKind::Claim => claims.push(item),
            EvidenceKind::Judgment => judgments.push(item),
        }
    }
    let next_offset = compute_next_offset(offset, page_len, total);
    Ok(EvidenceReadPage {
        observations,
        claims,
        judgments,
        total: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Requête filtrée et paginée SearchEvents avec tri croissant ou décroissant"
)]
fn search_events_conn(
    conn: &Connection,
    query: &SearchEventsQuery,
) -> Result<EventSearchPage, StoreError> {
    let limit = bounded_limit(query.limit, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT);
    let offset = i64::from(query.offset.unwrap_or(0));
    let proj = query.project_id.map(|id| id.to_string());
    let after_seq = query
        .after_sequence
        .map(|s| i64::try_from(s.as_u64()).unwrap_or(i64::MAX));
    let before_seq = query
        .before_sequence
        .map(|s| i64::try_from(s.as_u64()).unwrap_or(i64::MAX));
    let from_ms = query.from_recorded_at_ms.map(|t| t.as_i64());
    let to_ms = query.to_recorded_at_ms.map(|t| t.as_i64());
    let text_pattern = query
        .text_contains
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("%{}%", escape_like(s.trim())));

    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM events
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR aggregate_type = ?2)
            AND (?3 IS NULL OR aggregate_id = ?3)
            AND (?4 IS NULL OR event_type = ?4)
            AND (?5 IS NULL OR actor_id = ?5)
            AND (?6 IS NULL OR sequence > ?6)
            AND (?7 IS NULL OR sequence <= ?7)
            AND (?8 IS NULL OR recorded_at_ms >= ?8)
            AND (?9 IS NULL OR recorded_at_ms <= ?9)
            AND (?10 IS NULL OR event_type LIKE ?10 ESCAPE '\\' OR payload_json LIKE ?10 ESCAPE '\\')",
        params![
            proj,
            query.aggregate_type,
            query.aggregate_id,
            query.event_type,
            query.actor_id,
            after_seq,
            before_seq,
            from_ms,
            to_ms,
            text_pattern,
        ],
        |r| r.get(0),
    )?;

    let sql = if query.descending {
        "SELECT sequence, event_id, stream_id, aggregate_type, aggregate_id,
                aggregate_revision, event_type, project_id, actor_id,
                occurred_at_ms, recorded_at_ms, payload_state, payload_json,
                causation_kind, causation_id, correlation_id
           FROM events
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR aggregate_type = ?2)
            AND (?3 IS NULL OR aggregate_id = ?3)
            AND (?4 IS NULL OR event_type = ?4)
            AND (?5 IS NULL OR actor_id = ?5)
            AND (?6 IS NULL OR sequence > ?6)
            AND (?7 IS NULL OR sequence <= ?7)
            AND (?8 IS NULL OR recorded_at_ms >= ?8)
            AND (?9 IS NULL OR recorded_at_ms <= ?9)
            AND (?10 IS NULL OR event_type LIKE ?10 ESCAPE '\\' OR payload_json LIKE ?10 ESCAPE '\\')
          ORDER BY sequence DESC
          LIMIT ?11 OFFSET ?12"
    } else {
        "SELECT sequence, event_id, stream_id, aggregate_type, aggregate_id,
                aggregate_revision, event_type, project_id, actor_id,
                occurred_at_ms, recorded_at_ms, payload_state, payload_json,
                causation_kind, causation_id, correlation_id
           FROM events
          WHERE (?1 IS NULL OR project_id = ?1)
            AND (?2 IS NULL OR aggregate_type = ?2)
            AND (?3 IS NULL OR aggregate_id = ?3)
            AND (?4 IS NULL OR event_type = ?4)
            AND (?5 IS NULL OR actor_id = ?5)
            AND (?6 IS NULL OR sequence > ?6)
            AND (?7 IS NULL OR sequence <= ?7)
            AND (?8 IS NULL OR recorded_at_ms >= ?8)
            AND (?9 IS NULL OR recorded_at_ms <= ?9)
            AND (?10 IS NULL OR event_type LIKE ?10 ESCAPE '\\' OR payload_json LIKE ?10 ESCAPE '\\')
          ORDER BY sequence ASC
          LIMIT ?11 OFFSET ?12"
    };

    let mut stmt = conn.prepare(sql)?;
    let items = stmt
        .query_map(
            params![
                proj,
                query.aggregate_type,
                query.aggregate_id,
                query.event_type,
                query.actor_id,
                after_seq,
                before_seq,
                from_ms,
                to_ms,
                text_pattern,
                limit,
                offset,
            ],
            map_event_row,
        )?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let next_offset = compute_next_offset(offset, items.len(), total);
    Ok(EventSearchPage {
        items,
        total: u64::try_from(total).unwrap_or(0),
        next_offset,
    })
}

fn map_report_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ReportSnapshotRecord, StoreError>> {
    let report_id: String = row.get(0)?;
    let project_id: Option<String> = row.get(1)?;
    let subject_kind: String = row.get(2)?;
    let subject_id: String = row.get(3)?;
    let schema_version: i64 = row.get(4)?;
    let boundary: String = row.get(5)?;
    let as_of_stream_id: String = row.get(6)?;
    let as_of_sequence: i64 = row.get(7)?;
    let access_policy_revision: i64 = row.get(8)?;
    let format: String = row.get(9)?;
    let sections_json: String = row.get(10)?;
    let missing_json: String = row.get(11)?;
    let content_hash: String = row.get(12)?;
    let created_by: String = row.get(13)?;
    let receipt_id: String = row.get(14)?;
    let created_at_ms: i64 = row.get(15)?;
    let data_workspace_id: Option<String> = row.get(16)?;

    Ok((|| -> Result<ReportSnapshotRecord, StoreError> {
        Ok(ReportSnapshotRecord {
            report_id: parse_uuid(&report_id)?,
            project_id: project_id.map(|s| s.parse::<ProjectId>()).transpose()?,
            subject_kind,
            subject_id,
            schema_version: u32::try_from(schema_version).unwrap_or(1),
            boundary,
            as_of_stream_id: as_of_stream_id.parse()?,
            as_of_sequence: Sequence::new(u64::try_from(as_of_sequence).unwrap_or(0)),
            access_policy_revision: Revision::new(
                u64::try_from(access_policy_revision).unwrap_or(0),
            ),
            format: ReportFormat::parse(&format)?,
            sections: serde_json::from_str(&sections_json)?,
            missing_sources: serde_json::from_str(&missing_json)?,
            content_hash: content_hash.parse()?,
            created_by_principal_id: created_by,
            command_receipt_id: receipt_id.parse()?,
            created_at_ms: TimestampMs::new(created_at_ms),
            data_workspace_id,
        })
    })())
}

fn map_evidence_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<EvidenceRecordView, StoreError>> {
    let evidence_id: String = row.get(0)?;
    let kind: String = row.get(1)?;
    let action_id: Option<String> = row.get(2)?;
    let run_id: Option<String> = row.get(3)?;
    let snapshot_ref: Option<String> = row.get(4)?;
    let object_hash: String = row.get(5)?;
    let producer_id: String = row.get(6)?;
    let observed_at_ms: i64 = row.get(7)?;
    let schema_version: i64 = row.get(8)?;
    let supersedes_id: Option<String> = row.get(9)?;
    let availability: String = row.get(10)?;
    let object_state: Option<String> = row.get(11)?;
    let byte_length: Option<i64> = row.get(12)?;
    let media_type: Option<String> = row.get(13)?;

    Ok((|| -> Result<EvidenceRecordView, StoreError> {
        Ok(EvidenceRecordView {
            evidence_id: parse_uuid(&evidence_id)?,
            kind: EvidenceKind::parse(&kind)?,
            action_id: action_id.map(|s| s.parse::<ActionId>()).transpose()?,
            run_id: run_id.map(|s| s.parse::<RunId>()).transpose()?,
            snapshot_ref,
            object_hash: object_hash.parse()?,
            producer_id,
            observed_at_ms: TimestampMs::new(observed_at_ms),
            schema_version: u32::try_from(schema_version).unwrap_or(1),
            supersedes_id: supersedes_id.as_deref().map(parse_uuid).transpose()?,
            availability,
            object_state,
            byte_length: byte_length.map(|n| u64::try_from(n).unwrap_or(0)),
            media_type,
        })
    })())
}

fn map_event_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ActivityEventItem, StoreError>> {
    let seq: i64 = row.get(0)?;
    let event_id: String = row.get(1)?;
    let stream_id: String = row.get(2)?;
    let aggregate_type: String = row.get(3)?;
    let aggregate_id: String = row.get(4)?;
    let aggregate_revision: i64 = row.get(5)?;
    let event_type: String = row.get(6)?;
    let project_id: Option<String> = row.get(7)?;
    let actor_id: String = row.get(8)?;
    let occurred_at_ms: i64 = row.get(9)?;
    let recorded_at_ms: i64 = row.get(10)?;
    let payload_state: String = row.get(11)?;
    let payload_str: String = row.get(12)?;
    let causation_kind: String = row.get(13)?;
    let causation_id: String = row.get(14)?;
    let correlation_id: String = row.get(15)?;

    Ok((|| -> Result<ActivityEventItem, StoreError> {
        let payload_json = match serde_json::from_str(&payload_str) {
            Ok(val) => val,
            Err(_) => Value::String(payload_str),
        };
        Ok(ActivityEventItem {
            sequence: Sequence::new(u64::try_from(seq).unwrap_or(0)),
            event_id: parse_uuid(&event_id)?,
            stream_id: stream_id.parse()?,
            aggregate_type,
            aggregate_id,
            aggregate_revision: Revision::new(u64::try_from(aggregate_revision).unwrap_or(1)),
            event_type,
            project_id: project_id.map(|s| s.parse::<ProjectId>()).transpose()?,
            actor_id,
            occurred_at_ms: TimestampMs::new(occurred_at_ms),
            recorded_at_ms: TimestampMs::new(recorded_at_ms),
            payload_state,
            payload_json,
            causation_kind,
            causation_id,
            correlation_id,
        })
    })())
}

#[cfg(test)]
mod tests {
    use super::{
        redact_inline_kv_secrets, redact_prefixed_tokens, redact_secrets_in_text,
        redact_url_credentials,
    };

    #[test]
    fn redacts_compound_inline_kv_secrets_including_hyphens_and_quotes() {
        let sample = "refresh_token=rt_1 access_token=at_2 client_secret=cs_3 auth_token=au_4 session_secret=ss_5 custom-api-key=ak_6 svc_credentials=cr_7 signing_key=\"sk val\" mode=json count=5";
        assert_eq!(
            redact_inline_kv_secrets(sample),
            "refresh_token=[REDACTED] access_token=[REDACTED] client_secret=[REDACTED] auth_token=[REDACTED] session_secret=[REDACTED] custom-api-key=[REDACTED] svc_credentials=[REDACTED] signing_key=\"[REDACTED]\" mode=json count=5"
        );
        assert_eq!(
            redact_secrets_in_text("secret_token=st_1234"),
            "secret_token=[REDACTED]"
        );
    }

    #[test]
    fn redacts_extended_prefixed_tokens() {
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0In0.sig";
        let input = format!(
            "notion_old=secret_abcd1234 notion=ntn_12345678 gauth=ya29.a0AfB_test gapi=AIzaSyDummyKey123 jwt={jwt} basic=Basic dXNlcjpwYXNz"
        );
        let out = redact_prefixed_tokens(&input);
        assert_eq!(
            out,
            "notion_old=[REDACTED] notion=[REDACTED] gauth=[REDACTED] gapi=[REDACTED] jwt=[REDACTED] basic=Basic [REDACTED]"
        );
    }

    #[test]
    fn redacts_url_credentials_with_or_without_colon() {
        assert_eq!(
            redact_url_credentials("https://secret_token@host/path"),
            "https://[REDACTED]@host/path"
        );
        assert_eq!(
            redact_url_credentials("https://user:pass@host.example:8443/repo?a=1"),
            "https://[REDACTED]@host.example:8443/repo?a=1"
        );
        assert_eq!(
            redact_url_credentials("https://host.example/no-creds"),
            "https://host.example/no-creds"
        );
    }
}
