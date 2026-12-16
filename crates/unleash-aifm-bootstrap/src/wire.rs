// SPDX-License-Identifier: Apache-2.0
//! Structures wire fermées et validation cryptographique du protocole AIFM C12 (`ADR-24`).

use std::collections::BTreeMap;
use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::de::{self, Deserializer};
use serde::ser::{SerializeStruct as _, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use unleash_domain::Sha256Digest;
use unleash_protocol::from_json_str_strict;
use uuid::Uuid;

use crate::error::BootstrapError;

/// Version de schéma de la requête `/internal/v1/worker-missions/fetch`.
pub const SCHEMA_MISSION_REQUEST_V1: &str = "aifm.worker-mission-request.v1";

/// Version de schéma de la réponse manifeste v1 de `/fetch` (`commit_review` historique).
pub const SCHEMA_MANIFEST_V1: &str = "aifm.worker-mission.v1";

/// Version de schéma de la réponse manifeste v2 universelle de `/fetch` (`ADR-25`).
pub const SCHEMA_MANIFEST_V2: &str = "aifm.worker-mission.v2";

/// Version de schéma du bundle d'exécution webhook & pièces assainies (`Mandat 08`).
pub const SCHEMA_WORKFLOW_EXECUTION_V1: &str = "aifm.workflow-execution.v1";

/// Version de schéma de la requête `/internal/v1/worker-missions/webhook-attachment-page`.
pub const SCHEMA_ATTACHMENT_PAGE_REQUEST_V1: &str = "aifm.worker.attachment-page.request.v1";

/// Version de schéma de la réponse `/internal/v1/worker-missions/webhook-attachment-page`.
pub const SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1: &str = "aifm.worker.attachment-page.v1";

/// Version de schéma de la requête `/internal/v1/worker-missions/acknowledge`.
pub const SCHEMA_ACK_REQUEST_V1: &str = "aifm.worker-acknowledgement-request.v1";

/// Version de schéma de la requête `/internal/v1/worker-missions/acknowledgement`.
pub const SCHEMA_ACK_READ_REQUEST_V1: &str = "aifm.worker-acknowledgement-read.v1";

/// Version de schéma du reçu durable retourné par `/acknowledge` et `/acknowledgement`.
pub const SCHEMA_ACK_RECEIPT_V1: &str = "aifm.worker-acknowledgement.v1";

/// Version de schéma de la requête `/internal/v1/worker-missions/claim-start`.
pub const SCHEMA_START_CLAIM_REQUEST_V1: &str = "aifm.worker-start-claim-request.v1";

/// Version de schéma de la réponse atomique de `/claim-start`.
pub const SCHEMA_START_CLAIM_V1: &str = "aifm.worker-start-claim.v1";

/// Version de schéma de la requête `/internal/v1/worker-missions/review-context`.
pub const SCHEMA_REVIEW_CONTEXT_REQUEST_V1: &str = "aifm.worker-review-context-request.v1";

/// Version de schéma du contexte approuvé retourné par `/review-context`.
pub const SCHEMA_REVIEW_CONTEXT_V1: &str = "aifm.worker-review-context.v1";

/// Version de schéma de la requête `/internal/v1/worker-missions/review-report`.
pub const SCHEMA_REVIEW_REPORT_REQUEST_V1: &str = "aifm.worker-review-report-request.v1";

/// Version de schéma de la requête `/internal/v1/worker-missions/review-report/read`.
pub const SCHEMA_REVIEW_REPORT_READ_V1: &str = "aifm.worker-review-report-read.v1";

/// Version de schéma du reçu durable retourné par `/review-report` et `/review-report/read`.
pub const SCHEMA_REVIEW_REPORT_V1: &str = "aifm.worker-review-report.v1";

/// Version de schéma des erreurs structurées AIFM C12.
pub const SCHEMA_ERROR_V1: &str = "aifm.worker-mission-error.v1";

/// Statut nominal du reçu durable AIFM confirmant l'enregistrement de la déclaration worker.
pub const STATUS_WORKER_DECLARATION_RECORDED: &str = "WORKER_DECLARATION_RECORDED";

/// Statut nominal du reçu durable AIFM confirmant l'enregistrement d'un rapport de revue.
pub const STATUS_WORKER_REVIEW_RECORDED: &str = "WORKER_REVIEW_RECORDED";

/// Code de conflit sur `/acknowledge` ou `/acknowledgement`.
pub const ERR_ACKNOWLEDGEMENT_CONFLICT: &str = "ACKNOWLEDGEMENT_CONFLICT";

/// Code de conflit sur `/claim-start` (`start_claim` consommé différemment).
pub const ERR_START_CLAIM_CONFLICT: &str = "START_CLAIM_CONFLICT";

/// Code `409` retourné par `/review-report/read` quand aucun rapport n'est encore enregistré.
pub const ERR_REVIEW_REPORT_NOT_RECORDED: &str = "REVIEW_REPORT_NOT_RECORDED";

/// Code `409` retourné par `/review-report` ou `/review-report/read` en cas de divergence durable.
pub const ERR_REVIEW_REPORT_CONFLICT: &str = "REVIEW_REPORT_CONFLICT";

/// Plafond strict en octets pour les requêtes JSON ordinaires envoyées à AIFM C12 (`4 KiB`).
pub const MAX_REQUEST_BYTES: usize = 4_096;

/// Plafond strict en octets pour la réponse manifeste de `/fetch` (`2 MiB`).
pub const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;

/// Plafond strict en octets des octets bruts décodés du workflow (`1 MiB`).
pub const MAX_WORKFLOW_BYTES: usize = 1_048_576;

/// Plafond strict en octets pour la réponse reçu de `/acknowledge`, `/acknowledgement` et `/claim-start` (`16 KiB`).
pub const MAX_RECEIPT_BYTES: usize = 16 * 1024;

/// Plafond strict en octets pour `/review-context`, `/review-report` et `/review-report/read` (`64 KiB`).
pub const MAX_REVIEW_BYTES: usize = 65_536;

/// Plafond strict en octets JSON ASCII canoniques pour `report_markdown` (`32 KiB`).
pub const MAX_REVIEW_MARKDOWN_JSON_BYTES: usize = 32_768;

/// Plafond strict en octets JSON ASCII canoniques pour `task` (`16 KiB`).
pub const MAX_REVIEW_TASK_JSON_BYTES: usize = 16_384;

/// Longueur maximale encodée en Base64 pour `MAX_WORKFLOW_BYTES`.
const MAX_WORKFLOW_BASE64_BYTES: usize = MAX_WORKFLOW_BYTES.div_ceil(3) * 4;

/// En-tête HTTP portant le digest SHA-256 du corps exact retourné par `/fetch`.
pub const HEADER_MANIFEST_SHA256: &str = "X-AIFM-Manifest-SHA256";

/// En-tête HTTP portant le digest SHA-256 du corps exact retourné par `/acknowledge` et `/acknowledgement`.
pub const HEADER_RECEIPT_SHA256: &str = "X-AIFM-Receipt-SHA256";

/// Requête fermée pour `POST /internal/v1/worker-missions/fetch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerMissionRequest {
    /// Identifiant de contrat (`aifm.worker-mission-request.v1`).
    pub schema_version: String,
    /// Identifiant UUID canonique minuscule de la mission attribuée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// Identifiant UUID canonique minuscule de la tentative attribuée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
}

impl WorkerMissionRequest {
    /// Construit une requête `/fetch` canonique pour une paire `(mission_id, attempt_id)`.
    #[must_use]
    pub fn new(mission_id: Uuid, attempt_id: Uuid) -> Self {
        Self {
            schema_version: String::from(SCHEMA_MISSION_REQUEST_V1),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
        }
    }
}

/// Coordonnées de la mission attribuée dans le manifeste `/fetch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestMission {
    /// Identifiant UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// Identifiant UUID du tenant.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub tenant_id: String,
    /// Identifiant UUID du projet AIFM.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub project_id: String,
    /// Identifiant UUID du run AIFM.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub run_id: String,
    /// Identifiant UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Génération active C12 (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub generation: i64,
    /// Identifiant logique du workflow attribué (`[a-z0-9][a-z0-9._-]{0,127}`).
    #[serde(deserialize_with = "deserialize_workflow_name")]
    pub workflow: String,
    /// Révision immuable AIFM (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub revision: i64,
    /// Identifiant UUID de l'installation Guard de confiance.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub installation_id: String,
    /// Empreinte attendue de la politique AI-Guard (`sha256:<64hex>`).
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub policy_digest: String,
    /// Empreinte attendue de l'image worker (`sha256:<64hex>`).
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub image_digest: String,
    /// Échéance Unix en secondes de l'attribution (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub expires_at: i64,
    /// Identifiant UUID optionnel du workspace métier/données (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_id: Option<String>,
    /// Slug canonique optionnel du workspace métier/données (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_slug: Option<String>,
    /// Autorisation optionnelle de lecture seule du workspace `public` (`ovpt.workspaces.v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_public_workspace_read: Option<bool>,
    /// Identifiant UUID optionnel du workspace `public` du tenant (`ovpt.workspaces.v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_workspace_id: Option<String>,
}

/// Définition de workflow publiée incluse dans le manifeste `/fetch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestWorkflow {
    /// Nom logique du workflow (`[a-z0-9][a-z0-9._-]{0,127}`).
    #[serde(deserialize_with = "deserialize_workflow_name")]
    pub name: String,
    /// Révision immuable AIFM (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub revision: i64,
    /// Empreinte SHA-256 des octets bruts approuvés (`sha256:<64hex>`).
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub digest: String,
    /// Octets bruts du workflow encodés en Base64 standard avec padding.
    pub content_base64: String,
    /// Identité de l'auteur vérifié ayant publié cette révision (`1..=256`).
    #[serde(deserialize_with = "deserialize_publisher")]
    pub published_by: String,
}

/// Type de mission supporté par `worker-missions.v2` (`ADR-25`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissionKind {
    /// Exécution d'un workflow versionné `unleash.workflow.v1.2`.
    WorkflowRun,
    /// Exécution d'une procédure réutilisable ou d'un rapport récurrent (`F019`).
    AutomationReplay,
    /// Diagnostic, tests et patch sur snapshot isolé (`unleash-process-host`).
    CodeDiagnosticJ05,
    /// Recherche et extraction Web sourcées (`web_fetch` via proxy egress local chaîné vers le médiateur `AI-Guard`, `OPUS-031`).
    WebResearch,
    /// Revue de commit historique `abc@7` (`ADR-24`).
    CommitReview,
}

impl MissionKind {
    /// Représentation canonique `snake_case`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WorkflowRun => "workflow_run",
            Self::AutomationReplay => "automation_replay",
            Self::CodeDiagnosticJ05 => "code_diagnostic_j05",
            Self::WebResearch => "web_research",
            Self::CommitReview => "commit_review",
        }
    }
}

impl std::fmt::Display for MissionKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Politique d'exécution modèle déclarée par une mission ou configuration worker (`ADR-25`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerModelPolicy {
    /// Aucun appel modèle transitif autorisé (`INV-018`).
    Forbidden,
    /// Inférence locale stricte (`Ollama`/`llama.cpp`/`LM Studio`), `allow_external=false`.
    LocalOnly,
    /// Appels modèles bornés autorisés (relais `aifm_c14_relay` en mode worker Zero-Secret).
    AllowedBounded,
}

impl WorkerModelPolicy {
    /// Représentation canonique `snake_case`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::LocalOnly => "local_only",
            Self::AllowedBounded => "allowed_bounded",
        }
    }
}

impl std::fmt::Display for WorkerModelPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Page rasterisée propre (PNG) issue du pipeline CDR AIFM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SanitizedAttachmentPageV1 {
    /// Numéro de page 1-indexé.
    pub page_number: u32,
    /// Type MIME vérifié (`image/png` ou `image/webp`).
    pub mime: String,
    /// Empreinte SHA-256 de la page PNG désarmée.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub sha256: String,
    /// Largeur en pixels de la page rasterisée.
    pub width: u32,
    /// Hauteur en pixels de la page rasterisée.
    pub height: u32,
    /// Taille en octets de la page rasterisée.
    pub size_bytes: u64,
}

/// Pièce jointe assainie (CDR images ou extraction directe `trusted`) dans le bundle d'exécution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowExecutionAttachmentV1 {
    /// Identifiant UUID de la pièce jointe assainie.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attachment_id: String,
    /// Nom de fichier assaini.
    pub filename: String,
    /// Type MIME réel détecté par magic bytes.
    pub detected_mime: String,
    /// Politique de confiance appliquée (`untrusted` ou `trusted`).
    pub trust_mode: String,
    /// Statut CDR (`SANITIZED` ou `DIRECT_TRUSTED`).
    pub cdr_status: String,
    /// Nombre de pages rasterisées disponibles.
    pub sanitized_pages_count: u32,
    /// Métadonnées et empreintes SHA-256 des pages rasterisées propres.
    #[serde(default)]
    pub sanitized_pages: Vec<SanitizedAttachmentPageV1>,
    /// Texte OCR ou statique assaini extrait par le worker CDR.
    #[serde(default)]
    pub sanitized_text: Option<String>,
    /// Rapport CDR détaillé (éléments neutralisés, DPI, digests).
    #[serde(default)]
    pub cdr_report: Value,
}

/// Configuration relais LLM C14 Zero-Secret embarquée dans le bundle d'exécution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowExecutionC14RelayV1 {
    /// Route interne mTLS C12 du relais LLM C14.
    pub endpoint: String,
    /// Garantie Worker Zero-Secret (doit valoir `true`).
    pub zero_secret: bool,
}

/// Politique `GuardPort` v1.1 embarquée dans le bundle d'exécution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowExecutionGuardPortV1 {
    /// Version du protocole `GuardPort` (`v1.1`).
    pub version: String,
    /// Approbation humaine obligatoire pour tout effet externe.
    pub require_approval_for_external_effects: bool,
    /// Niveau MFA requis (`urn:ovpt:loa:2`).
    pub mfa_acr: String,
}

/// Bundle canonique `aifm.workflow-execution.v1` livré au worker éphémère Unleash au démarrage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowExecutionBundleV1 {
    /// Version de schéma (`aifm.workflow-execution.v1`).
    pub schema_version: String,
    /// Identifiant UUID de l'événement webhook AIFM.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub event_uid: String,
    /// Identifiant UUID du trigger webhook AIFM.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub trigger_id: String,
    /// Mode de confiance des pièces jointes (`untrusted` ou `trusted`).
    pub trust_mode: String,
    /// Empreinte SHA-256 attendue du workflow publié.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub workflow_sha256: String,
    /// Variables d'entrée mappées déclarativement vers le workflow.
    #[serde(default)]
    pub inputs: Value,
    /// Liste des seules pièces jointes assainies (zéro original brut).
    #[serde(default)]
    pub attachments: Vec<WorkflowExecutionAttachmentV1>,
    /// Configuration du relais LLM C14 Zero-Secret.
    pub c14_relay: WorkflowExecutionC14RelayV1,
    /// Politique `GuardPort` v1.1 d'approbation humaine 4-yeux.
    pub guardport: WorkflowExecutionGuardPortV1,
    /// Identifiant UUID non-nil du workspace métier/données (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_id: Option<String>,
    /// Slug canonique ASCII du workspace métier/données (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_slug: Option<String>,
    /// Indique si la lecture seule du workspace `public` est autorisée par la politique C12.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_public_workspace_read: Option<bool>,
    /// Identifiant UUID optionnel du workspace `public` du tenant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_workspace_id: Option<String>,
}

impl WorkflowExecutionBundleV1 {
    /// Valide strictement les invariants CDR / Zero-Secret du bundle avant exécution du DAG.
    ///
    /// # Errors
    ///
    /// Retourne une erreur si la version de schéma, le `trust_mode`, l'invariant Zero-Secret,
    /// le statut CDR, le périmètre workspace ou le type MIME d'une page assainie viole le contrat.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != SCHEMA_WORKFLOW_EXECUTION_V1 {
            return Err(format!("schema_version inattendu: {}", self.schema_version));
        }
        if !matches!(self.trust_mode.as_str(), "untrusted" | "trusted") {
            return Err(format!("trust_mode invalide: {}", self.trust_mode));
        }
        if !self.c14_relay.zero_secret {
            return Err("Invariant Worker Zero-Secret violé (c14_relay.zero_secret=false)".into());
        }
        if let Some(ref ws_id) = self.data_workspace_id {
            let parsed = parse_canonical_uuid(ws_id)
                .map_err(|reason| format!("data_workspace_id invalide dans le bundle: {reason}"))?;
            if parsed.is_nil() {
                return Err("data_workspace_id nul interdit dans le bundle".into());
            }
        }
        if let Some(ref slug) = self.data_workspace_slug {
            crate::workspace_scope::validate_workspace_slug(slug).map_err(|err| err.to_string())?;
        }
        if let Some(ref pub_id) = self.public_workspace_id {
            let parsed = parse_canonical_uuid(pub_id).map_err(|reason| {
                format!("public_workspace_id invalide dans le bundle: {reason}")
            })?;
            if parsed.is_nil() {
                return Err("public_workspace_id nul interdit dans le bundle".into());
            }
        }
        for att in &self.attachments {
            if att.cdr_status == "REJECTED_ATTACHMENT" {
                return Err(format!(
                    "Pièce jointe rejetée interdite dans le bundle: {}",
                    att.filename
                ));
            }
            if att.trust_mode == "untrusted" && att.cdr_status != "SANITIZED" {
                return Err(format!(
                    "Pièce untrusted non désarmée par CDR refusée fail-closed: {}",
                    att.filename
                ));
            }
            for page in &att.sanitized_pages {
                if page.mime != "image/png" && page.mime != "image/webp" {
                    return Err(format!(
                        "Type MIME page assainie non autorisé: {}",
                        page.mime
                    ));
                }
            }
        }
        Ok(())
    }

    /// Vérifie qu'une page PNG téléchargée depuis C12 correspond exactement au digest SHA-256 annoncé.
    ///
    /// # Errors
    ///
    /// Retourne une erreur si l'identifiant de pièce jointe ou le numéro de page est inconnu,
    /// si les octets ne commencent pas par la signature PNG ou si le digest SHA-256 diverge.
    pub fn verify_sanitized_page_bytes(
        &self,
        attachment_id: &str,
        page_number: u32,
        png_bytes: &[u8],
    ) -> Result<(), String> {
        let att = self
            .attachments
            .iter()
            .find(|a| a.attachment_id == attachment_id)
            .ok_or_else(|| "attachment_id absent du bundle".to_string())?;
        let page = att
            .sanitized_pages
            .iter()
            .find(|p| p.page_number == page_number)
            .ok_or_else(|| "page_number absent du bundle".to_string())?;
        if !png_bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err("Page CDR reçue n'est pas un PNG valide".into());
        }
        let actual = prefixed_sha256(png_bytes);
        if actual != page.sha256 {
            return Err(format!(
                "Digest SHA-256 page CDR divergent (attendu {}, obtenu {actual})",
                page.sha256
            ));
        }
        Ok(())
    }
}

/// Taille maximale d'une réponse `/internal/v1/worker-missions/webhook-attachment-page` (8 MiB).
pub const MAX_ATTACHMENT_PAGE_BYTES: usize = 8 * 1024 * 1024;

/// Requête fermée pour `POST /internal/v1/worker-missions/webhook-attachment-page`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerWebhookAttachmentPageRequest {
    /// Version de schéma (`aifm.worker.attachment-page.request.v1`).
    pub schema_version: String,
    /// UUID canonique de la mission attribuée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID canonique de la pièce jointe assainie.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attachment_id: String,
    /// Numéro de page 1-indexé (`1..=200`).
    pub page_number: u32,
}

impl WorkerWebhookAttachmentPageRequest {
    /// Construit une requête fermée pour récupérer une page PNG assainie depuis AIFM C12.
    #[must_use]
    pub fn new(mission_id: Uuid, attempt_id: Uuid, attachment_id: Uuid, page_number: u32) -> Self {
        Self {
            schema_version: String::from(SCHEMA_ATTACHMENT_PAGE_REQUEST_V1),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            attachment_id: attachment_id.hyphenated().to_string(),
            page_number,
        }
    }
}

/// Réponse fermée de `POST /internal/v1/worker-missions/webhook-attachment-page`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerWebhookAttachmentPageResponse {
    /// Version de schéma (`aifm.worker.attachment-page.v1`).
    pub schema_version: String,
    /// UUID canonique de la pièce jointe.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attachment_id: String,
    /// Numéro de page 1-indexé.
    pub page_number: u32,
    /// Type MIME vérifié (`image/png` ou `image/webp`).
    pub mime: String,
    /// Empreinte SHA-256 annoncée de la page rasterisée.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub sha256: String,
    /// Largeur en pixels.
    pub width: u32,
    /// Hauteur en pixels.
    pub height: u32,
    /// Image PNG assainie encodée en Base64 standard.
    pub content_base64: String,
}

impl WorkerWebhookAttachmentPageResponse {
    /// Décode le contenu Base64 et vérifie l'en-tête PNG ainsi que l'empreinte SHA-256
    /// contre le bundle `aifm.workflow-execution.v1` épinglé.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si le schéma, le Base64, les magic bytes
    /// PNG ou l'empreinte SHA-256 divergent du bundle.
    pub fn decode_and_verify_png(
        &self,
        bundle: &WorkflowExecutionBundleV1,
    ) -> Result<Vec<u8>, BootstrapError> {
        if self.schema_version != SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!("schema_version page CDR inattendu: {}", self.schema_version),
            });
        }
        let png_bytes = BASE64_STANDARD
            .decode(self.content_base64.trim().as_bytes())
            .map_err(|err| BootstrapError::IntegrityViolation {
                reason: format!("décodage base64 page CDR échoué: {err}"),
            })?;
        let actual_sha = prefixed_sha256(&png_bytes);
        if actual_sha != self.sha256 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "digest SHA-256 page CDR incohérent avec la réponse ({} != {})",
                    actual_sha, self.sha256
                ),
            });
        }
        bundle
            .verify_sanitized_page_bytes(&self.attachment_id, self.page_number, &png_bytes)
            .map_err(|reason| BootstrapError::IntegrityViolation { reason })?;
        Ok(png_bytes)
    }
}

/// Décode strictement une réponse `/internal/v1/worker-missions/webhook-attachment-page`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille dépasse [`MAX_ATTACHMENT_PAGE_BYTES`],
/// si l'UTF-8 ou le JSON est invalide ou si `schema_version` diffère de
/// [`SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1`].
pub fn decode_webhook_attachment_page_strict(
    body: &[u8],
) -> Result<WorkerWebhookAttachmentPageResponse, BootstrapError> {
    if body.is_empty() || body.len() > MAX_ATTACHMENT_PAGE_BYTES {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "taille réponse /webhook-attachment-page hors bornes ({} octets)",
                body.len()
            ),
        });
    }
    let text = std::str::from_utf8(body).map_err(|err| BootstrapError::IntegrityViolation {
        reason: format!("réponse /webhook-attachment-page non UTF-8: {err}"),
    })?;
    let resp: WorkerWebhookAttachmentPageResponse =
        from_json_str_strict(text).map_err(|err| BootstrapError::IntegrityViolation {
            reason: format!("réponse /webhook-attachment-page invalide: {err}"),
        })?;
    if resp.schema_version != SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version inattendu '{}' (attendu '{}')",
                resp.schema_version, SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1
            ),
        });
    }
    Ok(resp)
}

/// Manifeste complet retourné par `POST /internal/v1/worker-missions/fetch` (`v1` ou `v2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerMissionManifest {
    /// Identifiant de contrat (`aifm.worker-mission.v1` ou `aifm.worker-mission.v2`).
    pub schema_version: String,
    /// Attribution vérifiée côté AIFM.
    pub mission: ManifestMission,
    /// Publication de workflow figée.
    pub workflow: ManifestWorkflow,
    /// Identifiant UUID de l'admission Guard courante rapprochée par AIFM.
    pub admission_id: String,
    /// Nature de mission (`commit_review` par défaut pour `v1`, obligatoire pour `v2`).
    pub mission_kind: MissionKind,
    /// Autorisation explicite d'appel externe (`None` en `v1`, optionnel en `v2`).
    pub allow_external: Option<bool>,
    /// Politique modèle optionnelle (`v2`).
    pub model_policy: Option<WorkerModelPolicy>,
    /// Profil egress optionnel (`v2`, ex. `none`, `c12_only`, `connect_permits`).
    pub egress_profile: Option<String>,
    /// Bundle d'exécution webhook & pièces jointes assainies (`aifm.workflow-execution.v1`).
    pub workflow_execution_bundle: Option<Box<WorkflowExecutionBundleV1>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerMissionManifestV1Raw {
    schema_version: String,
    mission: ManifestMission,
    workflow: ManifestWorkflow,
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    admission_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerMissionManifestV2Raw {
    schema_version: String,
    mission: ManifestMission,
    workflow: ManifestWorkflow,
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    admission_id: String,
    mission_kind: MissionKind,
    #[serde(default)]
    allow_external: Option<bool>,
    #[serde(default)]
    model_policy: Option<WorkerModelPolicy>,
    #[serde(default, deserialize_with = "deserialize_optional_egress_profile")]
    egress_profile: Option<String>,
    #[serde(default)]
    workflow_execution_bundle: Option<Box<WorkflowExecutionBundleV1>>,
}

impl<'de> Deserialize<'de> for WorkerMissionManifest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let Some(version) = value.get("schema_version").and_then(Value::as_str) else {
            return Err(de::Error::custom(
                "champ schema_version manquant ou non textuel dans le manifeste",
            ));
        };
        match version {
            SCHEMA_MANIFEST_V1 => {
                let raw: WorkerMissionManifestV1Raw =
                    serde_json::from_value(value).map_err(de::Error::custom)?;
                Ok(Self {
                    schema_version: raw.schema_version,
                    mission: raw.mission,
                    workflow: raw.workflow,
                    admission_id: raw.admission_id,
                    mission_kind: MissionKind::CommitReview,
                    allow_external: None,
                    model_policy: None,
                    egress_profile: None,
                    workflow_execution_bundle: None,
                })
            }
            SCHEMA_MANIFEST_V2 => {
                let raw: WorkerMissionManifestV2Raw =
                    serde_json::from_value(value).map_err(de::Error::custom)?;
                if let Some(ref bundle) = raw.workflow_execution_bundle {
                    bundle.validate().map_err(de::Error::custom)?;
                }
                Ok(Self {
                    schema_version: raw.schema_version,
                    mission: raw.mission,
                    workflow: raw.workflow,
                    admission_id: raw.admission_id,
                    mission_kind: raw.mission_kind,
                    allow_external: raw.allow_external,
                    model_policy: raw.model_policy,
                    egress_profile: raw.egress_profile,
                    workflow_execution_bundle: raw.workflow_execution_bundle,
                })
            }
            other => Err(de::Error::custom(format!(
                "schema_version manifeste inattendu '{other}' (attendu '{SCHEMA_MANIFEST_V1}' ou '{SCHEMA_MANIFEST_V2}')"
            ))),
        }
    }
}

impl Serialize for WorkerMissionManifest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if self.schema_version == SCHEMA_MANIFEST_V1 {
            let mut state = serializer.serialize_struct("WorkerMissionManifest", 4)?;
            state.serialize_field("schema_version", &self.schema_version)?;
            state.serialize_field("mission", &self.mission)?;
            state.serialize_field("workflow", &self.workflow)?;
            state.serialize_field("admission_id", &self.admission_id)?;
            return state.end();
        }
        let field_count = 5
            + usize::from(self.allow_external.is_some())
            + usize::from(self.model_policy.is_some())
            + usize::from(self.egress_profile.is_some())
            + usize::from(self.workflow_execution_bundle.is_some());
        let mut state = serializer.serialize_struct("WorkerMissionManifest", field_count)?;
        state.serialize_field("schema_version", &self.schema_version)?;
        state.serialize_field("mission", &self.mission)?;
        state.serialize_field("workflow", &self.workflow)?;
        state.serialize_field("admission_id", &self.admission_id)?;
        state.serialize_field("mission_kind", &self.mission_kind)?;
        if let Some(allow_external) = self.allow_external {
            state.serialize_field("allow_external", &allow_external)?;
        }
        if let Some(model_policy) = self.model_policy {
            state.serialize_field("model_policy", &model_policy)?;
        }
        if let Some(ref egress_profile) = self.egress_profile {
            state.serialize_field("egress_profile", egress_profile)?;
        }
        if let Some(ref bundle) = self.workflow_execution_bundle {
            state.serialize_field("workflow_execution_bundle", bundle)?;
        }
        state.end()
    }
}

impl WorkerMissionManifest {
    /// Retourne le type effectif de mission (`commit_review` par défaut pour `v1`).
    #[must_use]
    pub const fn effective_mission_kind(&self) -> MissionKind {
        self.mission_kind
    }

    /// Indique si le manifeste suit le contrat `aifm.worker-mission.v2`.
    #[must_use]
    pub fn is_v2(&self) -> bool {
        self.schema_version == SCHEMA_MANIFEST_V2
    }

    /// Décode les octets du workflow depuis `workflow.content_base64`, borne la taille à `1 MiB`
    /// et vérifie que le SHA-256 calculé coïncide exactement avec `workflow.digest`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si le Base64 est invalide, vide, dépasse
    /// `1 MiB`, n'est pas de l'UTF-8 valide ou si son SHA-256 diffère de `workflow.digest`.
    pub fn decode_and_verify_workflow_utf8(
        &self,
    ) -> Result<(String, Sha256Digest), BootstrapError> {
        match self.schema_version.as_str() {
            SCHEMA_MANIFEST_V1 => {
                if self.mission_kind != MissionKind::CommitReview
                    || self.allow_external.is_some()
                    || self.model_policy.is_some()
                    || self.egress_profile.is_some()
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "manifeste v1 incompatible avec des attributs worker-missions.v2",
                        ),
                    });
                }
            }
            SCHEMA_MANIFEST_V2 => {}
            other => {
                return Err(BootstrapError::IntegrityViolation {
                    reason: format!(
                        "schema_version manifeste inattendu '{other}' (attendu '{SCHEMA_MANIFEST_V1}' ou '{SCHEMA_MANIFEST_V2}')"
                    ),
                });
            }
        }
        if self.workflow.content_base64.is_empty()
            || self.workflow.content_base64.len() > MAX_WORKFLOW_BASE64_BYTES
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "taille content_base64 hors bornes ({} octets)",
                    self.workflow.content_base64.len()
                ),
            });
        }
        let raw_bytes = BASE64_STANDARD
            .decode(self.workflow.content_base64.as_bytes())
            .map_err(|err| BootstrapError::IntegrityViolation {
                reason: format!("décodage base64 standard du workflow échoué : {err}"),
            })?;
        if raw_bytes.is_empty() || raw_bytes.len() > MAX_WORKFLOW_BYTES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "taille du workflow décodé hors bornes ({} octets, max {MAX_WORKFLOW_BYTES})",
                    raw_bytes.len()
                ),
            });
        }
        let computed = Sha256Digest::from_bytes(&raw_bytes);
        if computed.as_prefixed_str() != self.workflow.digest {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "empreinte du workflow décodé divergente : calculée {}, attendue {}",
                    computed.as_prefixed_str(),
                    self.workflow.digest
                ),
            });
        }
        let text =
            String::from_utf8(raw_bytes).map_err(|err| BootstrapError::IntegrityViolation {
                reason: format!("octets du workflow non UTF-8 : {err}"),
            })?;
        Ok((text, computed))
    }
}

/// Déclaration complète d'application et de relecture du workflow auprès du daemon Unleash
/// (18 champs exacts alignés sur `infra/orchestration/missions.py::AppliedWorkflow`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppliedWorkflowReport {
    /// Révision AIFM attribuée (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub revision: i64,
    /// Empreinte SHA-256 des octets bruts AIFM (`sha256:<64hex>`).
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub digest: String,
    /// Identifiant UUID de l'admission Guard courante.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub admission_id: String,
    /// Génération C12 de la tentative (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub generation: i64,
    /// Échéance Unix en secondes de l'attribution (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub expires_at: i64,
    /// SHA Git complet (40 hexadécimaux minuscules) de la build Unleash embarquée.
    #[serde(deserialize_with = "deserialize_git_revision_40")]
    pub unleash_revision: String,
    /// UUID de lignée d'autorité observé via `HelloResponse`.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub authority_generation: String,
    /// Époque du daemon observée via `HelloResponse` (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub daemon_epoch: i64,
    /// UUID de l'incarnation courante du daemon (`HelloResponse`).
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub daemon_instance_id: String,
    /// Identifiant logique du workflow relu sur `GetWorkflowVersion`.
    #[serde(deserialize_with = "deserialize_workflow_name")]
    pub workflow_id: String,
    /// UUID de la version publiée localement dans `unleashd`.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub workflow_version_id: String,
    /// Numéro de version local attribué par `unleashd` (`1..=u32::MAX`).
    #[serde(deserialize_with = "deserialize_positive_u32")]
    pub version: u32,
    /// Visibilité relue sur `GetWorkflowVersion` (`"published"`).
    #[serde(deserialize_with = "deserialize_published_visibility")]
    pub visibility: String,
    /// Empreinte du brouillon relue sur `GetWorkflowValidation` (`== digest`).
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub draft_digest: String,
    /// Empreinte normalisée JCS relue sur `GetWorkflowValidation`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub normalized_digest: String,
    /// Empreinte du contenu publié relue sur `GetWorkflowVersion` (`== normalized_digest`).
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub content_hash: String,
    /// UUID du rapport de validation relu.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub validation_report_id: String,
    /// UUID du projet local de publication.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub publication_project_id: String,
}

/// Requête fermée pour `POST /internal/v1/worker-missions/acknowledge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerAcknowledgementRequest {
    /// Identifiant de contrat (`aifm.worker-acknowledgement-request.v1`).
    pub schema_version: String,
    /// UUID canonique de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID canonique déterministe de l'acquittement.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub acknowledgement_id: String,
    /// Déclaration des 18 champs issus des relectures du daemon.
    pub report: AppliedWorkflowReport,
}

impl WorkerAcknowledgementRequest {
    /// Construit une requête `/acknowledge` fermée.
    #[must_use]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        acknowledgement_id: Uuid,
        report: AppliedWorkflowReport,
    ) -> Self {
        Self {
            schema_version: String::from(SCHEMA_ACK_REQUEST_V1),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            acknowledgement_id: acknowledgement_id.hyphenated().to_string(),
            report,
        }
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/acknowledgement`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerAcknowledgementReadRequest {
    /// Identifiant de contrat (`aifm.worker-acknowledgement-read.v1`).
    pub schema_version: String,
    /// UUID canonique de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
}

impl WorkerAcknowledgementReadRequest {
    /// Construit une requête de relecture `/acknowledgement` fermée.
    #[must_use]
    pub fn new(mission_id: Uuid, attempt_id: Uuid) -> Self {
        Self {
            schema_version: String::from(SCHEMA_ACK_READ_REQUEST_V1),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
        }
    }
}

/// Attribution vérifiée côté serveur incluse dans `server_verified.assignment`.
///
/// Contrairement au bloc `mission` de `/fetch`, `missions.py` sérialise `Assignment` avec
/// `scope: [tenant_id, project_id]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedAssignment {
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// Couple `[tenant_id, project_id]` en UUID canoniques minuscules.
    #[serde(deserialize_with = "deserialize_scope_pair")]
    pub scope: [String; 2],
    /// UUID du run AIFM.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub run_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Génération C12 active.
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub generation: i64,
    /// Identifiant logique du workflow.
    #[serde(deserialize_with = "deserialize_workflow_name")]
    pub workflow: String,
    /// Révision AIFM attribuée.
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub revision: i64,
    /// UUID de l'installation.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub installation_id: String,
    /// Empreinte attendue de la politique AI-Guard.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub policy_digest: String,
    /// Empreinte attendue de l'image worker.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub image_digest: String,
    /// Échéance Unix en secondes.
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub expires_at: i64,
}

impl VerifiedAssignment {
    /// Construit l'attribution attendue depuis un [`ManifestMission`] vérifié.
    #[must_use]
    pub fn from_manifest(mission: &ManifestMission) -> Self {
        Self {
            mission_id: mission.mission_id.clone(),
            scope: [mission.tenant_id.clone(), mission.project_id.clone()],
            run_id: mission.run_id.clone(),
            attempt_id: mission.attempt_id.clone(),
            generation: mission.generation,
            workflow: mission.workflow.clone(),
            revision: mission.revision,
            installation_id: mission.installation_id.clone(),
            policy_digest: mission.policy_digest.clone(),
            image_digest: mission.image_digest.clone(),
            expires_at: mission.expires_at,
        }
    }
}

/// Identité workload vérifiée par AIFM dans `server_verified.identity`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedWorkloadIdentity {
    /// Émetteur du jeton / de l'identité workload (`1..=512`).
    #[serde(deserialize_with = "deserialize_workload_identity_field")]
    pub issuer: String,
    /// Sujet authentifié (ex. `ServiceAccount`, `1..=512`).
    #[serde(deserialize_with = "deserialize_workload_identity_field")]
    pub subject: String,
    /// UUID du tenant associé.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub tenant_id: String,
    /// UUID de l'installation associée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub installation_id: String,
    /// Identifiant unique de l'instance/Pod (non vide, jamais uniquement blanc).
    #[serde(deserialize_with = "deserialize_non_blank_id")]
    pub instance_id: String,
}

/// Bloc `server_verified` du reçu durable AIFM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerVerifiedReceipt {
    /// Attribution vérifiée côté serveur.
    pub assignment: VerifiedAssignment,
    /// Identité workload authentifiée côté serveur.
    pub identity: VerifiedWorkloadIdentity,
    /// UUID de l'admission Guard courante rapprochée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub admission_id: String,
    /// Empreinte des octets publiés dans AIFM (`sha256:<64hex>`).
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub publication_digest: String,
}

/// Reçu durable retourné par `/acknowledge` et `/acknowledgement`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerAcknowledgementReceipt {
    /// Identifiant de contrat (`aifm.worker-acknowledgement.v1`).
    pub schema_version: String,
    /// Statut nominal attendu (`"WORKER_DECLARATION_RECORDED"`).
    pub status: String,
    /// UUID de l'acquittement persisté.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub acknowledgement_id: String,
    /// Horodatage Unix serveur en secondes (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub recorded_at: i64,
    /// Faits rapprochés côté serveur avec ses autorités.
    pub server_verified: ServerVerifiedReceipt,
    /// Copie exacte de la déclaration worker enregistrée.
    pub worker_report: AppliedWorkflowReport,
}

/// Code d'erreur public fermé retourné dans `aifm.worker-mission-error.v1` (`R7-011`).
///
/// Correspond exactement aux onze valeurs énumérées par `.claude/schemas/aifm-worker-mission-error.v1.schema.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AifmErrorCode {
    /// Requête malformée ou en dehors des bornes (`400`).
    InvalidRequest,
    /// Mission, admission ou identité workload non admise (`403`).
    MissionNotAdmitted,
    /// Endpoint inexistant (`404`).
    NotFound,
    /// Méthode HTTP non autorisée (`405`).
    MethodNotAllowed,
    /// Conflit sur l'acquittement durable (`/acknowledge` ou `/acknowledgement`, `409`).
    AcknowledgementConflict,
    /// Permission `/claim-start` déjà consommée différemment (`409`).
    StartClaimConflict,
    /// Rapport de revue non encore enregistré lors d'un `/review-report/read` (`409`).
    ReviewReportNotRecorded,
    /// Conflit durable sur le dépôt ou la lecture de revue (`409`).
    ReviewReportConflict,
    /// Corps de requête dépassant le plafond autorisé (`413`).
    BodyTooLarge,
    /// Type de média HTTP différent de `application/json` (`415`).
    UnsupportedMediaType,
    /// Service AIFM ou base de données momentanément indisponible (`503`).
    MissionUnavailable,
}

impl AifmErrorCode {
    /// Représentation filaire canonique `SCREAMING_SNAKE_CASE`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "INVALID_REQUEST",
            Self::MissionNotAdmitted => "MISSION_NOT_ADMITTED",
            Self::NotFound => "NOT_FOUND",
            Self::MethodNotAllowed => "METHOD_NOT_ALLOWED",
            Self::AcknowledgementConflict => "ACKNOWLEDGEMENT_CONFLICT",
            Self::StartClaimConflict => "START_CLAIM_CONFLICT",
            Self::ReviewReportNotRecorded => "REVIEW_REPORT_NOT_RECORDED",
            Self::ReviewReportConflict => "REVIEW_REPORT_CONFLICT",
            Self::BodyTooLarge => "BODY_TOO_LARGE",
            Self::UnsupportedMediaType => "UNSUPPORTED_MEDIA_TYPE",
            Self::MissionUnavailable => "MISSION_UNAVAILABLE",
        }
    }
}

impl std::fmt::Display for AifmErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Corps d'erreur fermé retourné par les endpoints AIFM C12.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerMissionError {
    /// Identifiant de contrat (`aifm.worker-mission-error.v1`).
    pub schema_version: String,
    /// Code d'erreur public stable issu du catalogue fermé (`R7-011`).
    pub code: AifmErrorCode,
    /// Indique si la requête peut être retentée à l'identique (`503`).
    pub retryable: bool,
}

/// Décision atomique retournée par `POST /internal/v1/worker-missions/claim-start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartClaimDisposition {
    /// Première consommation atomique accordée pour cette admission.
    #[serde(rename = "emit_once")]
    EmitOnce,
    /// Permission de démarrage déjà consommée antérieurement (`at-most-once`).
    #[serde(rename = "already_consumed")]
    AlreadyConsumed,
}

/// Requête fermée pour `POST /internal/v1/worker-missions/claim-start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerStartClaimRequest {
    /// Identifiant de contrat (`aifm.worker-start-claim-request.v1`).
    pub schema_version: String,
    /// UUID canonique minuscule de la mission attribuée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique minuscule de la tentative attribuée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID canonique minuscule de l'acquittement durable enregistré.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub acknowledgement_id: String,
    /// UUID canonique minuscule déterministe de la réclamation au départ.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub claim_id: String,
}

impl WorkerStartClaimRequest {
    /// Construit une requête `/claim-start` fermée.
    #[must_use]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        acknowledgement_id: Uuid,
        claim_id: Uuid,
    ) -> Self {
        Self {
            schema_version: String::from(SCHEMA_START_CLAIM_REQUEST_V1),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            acknowledgement_id: acknowledgement_id.hyphenated().to_string(),
            claim_id: claim_id.hyphenated().to_string(),
        }
    }
}

/// Réponse fermée retournée par `POST /internal/v1/worker-missions/claim-start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerStartClaim {
    /// Identifiant de contrat (`aifm.worker-start-claim.v1`).
    pub schema_version: String,
    /// UUID canonique minuscule de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique minuscule de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID canonique minuscule de l'acquittement.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub acknowledgement_id: String,
    /// UUID canonique minuscule de la réclamation.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub claim_id: String,
    /// Disposition atomique (`emit_once` ou `already_consumed`).
    pub disposition: StartClaimDisposition,
}

/// Requête fermée pour `POST /internal/v1/worker-missions/review-context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerReviewContextRequest {
    /// Identifiant de contrat (`aifm.worker-review-context-request.v1`).
    pub schema_version: String,
    /// UUID canonique minuscule de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique minuscule de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
}

impl WorkerReviewContextRequest {
    /// Construit une requête `/review-context` fermée.
    #[must_use]
    pub fn new(mission_id: Uuid, attempt_id: Uuid) -> Self {
        Self {
            schema_version: String::from(SCHEMA_REVIEW_CONTEXT_REQUEST_V1),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
        }
    }
}

/// Mandat métier fermé et approuvé d'une tâche de revue (`review-context.task`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerReviewTask {
    /// Rôle agent autorisé (`1..=2048` caractères Unicode).
    #[serde(deserialize_with = "deserialize_review_task_text")]
    pub agent_role: String,
    /// Objectif fermé de revue (`1..=2048` caractères Unicode).
    #[serde(deserialize_with = "deserialize_review_task_text")]
    pub objective: String,
    /// Entrées autorisées (`1..=64` chaînes de `1..=512` caractères).
    #[serde(deserialize_with = "deserialize_review_task_items")]
    pub inputs: Vec<String>,
    /// Outils autorisés (`1..=64` chaînes de `1..=512` caractères).
    #[serde(deserialize_with = "deserialize_review_task_items")]
    pub tools: Vec<String>,
    /// Plafonds et bornes opérationnelles non vides.
    #[serde(deserialize_with = "deserialize_non_empty_limits")]
    pub limits: BTreeMap<String, Value>,
}

impl WorkerReviewTask {
    /// Sérialise `self` en JSON ASCII canonique (`sort_keys=True, ensure_ascii=True`) et vérifie
    /// la borne stricte `<= 16 384` octets.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si la sérialisation échoue ou dépasse
    /// `MAX_REVIEW_TASK_JSON_BYTES`.
    pub fn canonical_ascii_bytes(&self) -> Result<Vec<u8>, BootstrapError> {
        let value =
            serde_json::to_value(self).map_err(|err| BootstrapError::IntegrityViolation {
                reason: format!("sérialisation task JSON impossible : {err}"),
            })?;
        let encoded = canonical_ascii_json_bytes(&value)?;
        if encoded.len() > MAX_REVIEW_TASK_JSON_BYTES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "taille de review-context.task hors bornes ({} octets, max {MAX_REVIEW_TASK_JSON_BYTES})",
                    encoded.len()
                ),
            });
        }
        Ok(encoded)
    }

    /// Calcule l'empreinte `sha256:<64hex>` sur les octets JSON ASCII canoniques de `self`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si la sérialisation canonique ou le plafond
    /// échoue.
    pub fn canonical_ascii_digest(&self) -> Result<String, BootstrapError> {
        let bytes = self.canonical_ascii_bytes()?;
        Ok(prefixed_sha256(&bytes))
    }
}

/// Contexte métier approuvé retourné par `POST /internal/v1/worker-missions/review-context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerReviewContext {
    /// Identifiant de contrat (`aifm.worker-review-context.v1`).
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID du run AIFM.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub run_id: String,
    /// Génération C12 active (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub generation: i64,
    /// UUID du tenant.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub tenant_id: String,
    /// UUID du projet.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub project_id: String,
    /// UUID de l'installation Guard.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub installation_id: String,
    /// Identifiant logique du workflow (`[a-z0-9][a-z0-9._-]{0,127}`).
    #[serde(deserialize_with = "deserialize_workflow_name")]
    pub workflow_id: String,
    /// Révision immuable AIFM (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub revision: i64,
    /// Empreinte SHA-256 des octets bruts publiés dans AIFM.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub workflow_digest: String,
    /// Empreinte SHA-256 de la politique AI-Guard.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub policy_digest: String,
    /// Échéance Unix en secondes de l'attribution (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub expires_at: i64,
    /// UUID de l'admission Guard courante.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub admission_id: String,
    /// UUID de l'opération de dispatch AI-Guard.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub dispatch_operation_id: String,
    /// Référence de ticket sans blanc (`^[!-~]{1,128}$`).
    #[serde(deserialize_with = "deserialize_ticket_ref")]
    pub ticket_ref: String,
    /// Commit Git source sur 40 hexadécimaux minuscules (`^[0-9a-f]{40}$`).
    #[serde(deserialize_with = "deserialize_git_revision_40")]
    pub source_commit: String,
    /// UUID de l'acquittement durable.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub acknowledgement_id: String,
    /// UUID de la réclamation atomique au départ.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub claim_id: String,
    /// Tâche de revue approuvée.
    pub task: WorkerReviewTask,
    /// Empreinte `sha256:<64hex>` du JSON ASCII canonique de `task`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub task_digest: String,
}

impl WorkerReviewContext {
    /// Vérifie les invariants internes de contrat (`schema_version`, `task` <= `16 KiB` et `task_digest`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si un champ ou `task_digest` diverge.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_REVIEW_CONTEXT_V1 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version contexte de revue inattendu '{}' (attendu '{SCHEMA_REVIEW_CONTEXT_V1}')",
                    self.schema_version
                ),
            });
        }
        let expected_task_digest = self.task.canonical_ascii_digest()?;
        if self.task_digest != expected_task_digest {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "task_digest divergent : reçu {}, calculé {expected_task_digest}",
                    self.task_digest
                ),
            });
        }
        Ok(())
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/review-report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerReviewReportRequest {
    /// Identifiant de contrat (`aifm.worker-review-report-request.v1`).
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID de l'acquittement durable.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub acknowledgement_id: String,
    /// UUID de la réclamation au départ.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub claim_id: String,
    /// UUID unique du rapport produit.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub report_id: String,
    /// Référence de ticket liée au contexte (`^[!-~]{1,128}$`).
    #[serde(deserialize_with = "deserialize_ticket_ref")]
    pub ticket_ref: String,
    /// Commit source examiné (`^[0-9a-f]{40}$`).
    #[serde(deserialize_with = "deserialize_git_revision_40")]
    pub source_commit: String,
    /// Contenu Markdown du rapport (non blanc, `<= 32 768` octets JSON ASCII canoniques).
    #[serde(deserialize_with = "deserialize_report_markdown")]
    pub report_markdown: String,
}

impl WorkerReviewReportRequest {
    /// Construit et valide une requête fermée `/review-report`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si `ticket_ref`, `source_commit`,
    /// `report_markdown` ou la taille totale `<= 65 536` est hors bornes.
    #[expect(
        clippy::too_many_arguments,
        reason = "9 champs exacts exigés par le contrat fermé aifm.worker-review-report-request.v1"
    )]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        acknowledgement_id: Uuid,
        claim_id: Uuid,
        report_id: Uuid,
        ticket_ref: String,
        source_commit: String,
        report_markdown: String,
    ) -> Result<Self, BootstrapError> {
        validate_ticket_ref(&ticket_ref).map_err(|reason| BootstrapError::IntegrityViolation {
            reason: format!("ticket_ref invalide : {reason}"),
        })?;
        validate_git_revision_40(&source_commit).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("source_commit invalide : {reason}"),
            }
        })?;
        validate_report_markdown(&report_markdown)?;
        let req = Self {
            schema_version: String::from(SCHEMA_REVIEW_REPORT_REQUEST_V1),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            acknowledgement_id: acknowledgement_id.hyphenated().to_string(),
            claim_id: claim_id.hyphenated().to_string(),
            report_id: report_id.hyphenated().to_string(),
            ticket_ref,
            source_commit,
            report_markdown,
        };
        req.validate()?;
        Ok(req)
    }

    /// Valide les bornes fermées et la taille sérialisée `<= 65 536` octets.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas de dépassement ou format invalide.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_REVIEW_REPORT_REQUEST_V1 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version review-report-request inattendu '{}'",
                    self.schema_version
                ),
            });
        }
        validate_ticket_ref(&self.ticket_ref).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("ticket_ref invalide : {reason}"),
            }
        })?;
        validate_git_revision_40(&self.source_commit).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("source_commit invalide : {reason}"),
            }
        })?;
        validate_report_markdown(&self.report_markdown)?;
        let _ = encode_bounded_request_with_limit(self, MAX_REVIEW_BYTES)?;
        Ok(())
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/review-report/read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerReviewReportReadRequest {
    /// Identifiant de contrat (`aifm.worker-review-report-read.v1`).
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID de l'acquittement durable.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub acknowledgement_id: String,
    /// UUID de la réclamation au départ.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub claim_id: String,
    /// UUID du rapport recherché.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub report_id: String,
}

impl WorkerReviewReportReadRequest {
    /// Construit une requête `/review-report/read` fermée.
    #[must_use]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        acknowledgement_id: Uuid,
        claim_id: Uuid,
        report_id: Uuid,
    ) -> Self {
        Self {
            schema_version: String::from(SCHEMA_REVIEW_REPORT_READ_V1),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            acknowledgement_id: acknowledgement_id.hyphenated().to_string(),
            claim_id: claim_id.hyphenated().to_string(),
            report_id: report_id.hyphenated().to_string(),
        }
    }
}

/// Reçu durable retourné par `/review-report` et `/review-report/read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerReviewReportReceipt {
    /// Identifiant de contrat (`aifm.worker-review-report.v1`).
    pub schema_version: String,
    /// Statut nominal attendu (`"WORKER_REVIEW_RECORDED"`).
    pub status: String,
    /// Contexte complet de revue figé côté serveur.
    pub context: WorkerReviewContext,
    /// UUID de l'acquittement lié.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub acknowledgement_id: String,
    /// UUID de la réclamation liée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub claim_id: String,
    /// UUID du rapport persisté.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub report_id: String,
    /// Identifiant d'étape côté checkpoint AIFM (`== mission_id`).
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub step_id: String,
    /// Contenu Markdown persisté côté AIFM.
    #[serde(deserialize_with = "deserialize_report_markdown")]
    pub report_markdown: String,
}

/// Sérialise une valeur JSON au format ASCII canonique strict (`sort_keys=True`, sans espaces,
/// `ensure_ascii=True` avec paires de substitution UTF-16 minuscules comme Python `json.dumps`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si l'imbrication dépasse `128` niveaux ou si un
/// nombre non fini est rencontré.
pub fn canonical_ascii_json_bytes(value: &Value) -> Result<Vec<u8>, BootstrapError> {
    let mut out = String::new();
    write_canonical_json(value, &mut out, 0, true)?;
    Ok(out.into_bytes())
}

/// Sérialise une valeur JSON au format UTF-8 compact trié par ordre d'octets UTF-8 avec flottants
/// `serde_json`/ryu (aligné 1:1 avec AIFM C12 Rust, `AUD-X-010` ; sur le fil, `client.rs` émet
/// également `X-Request-Digest-Mode: raw-bytes-v1` selon l'arbitrage A14 = B).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si l'imbrication dépasse `128` niveaux ou si un
/// nombre non fini est rencontré.
pub fn canonical_utf8_json_bytes(value: &Value) -> Result<Vec<u8>, BootstrapError> {
    let mut out = String::new();
    write_canonical_json(value, &mut out, 0, false)?;
    Ok(out.into_bytes())
}

fn write_canonical_json(
    value: &Value,
    out: &mut String,
    depth: usize,
    ensure_ascii: bool,
) -> Result<(), BootstrapError> {
    if depth > 128 {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("profondeur JSON canonique supérieure à 128 niveaux"),
        });
    }
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                let _ = write!(out, "{i}");
            } else if let Some(u) = num.as_u64() {
                let _ = write!(out, "{u}");
            } else if let Some(f) = num.as_f64() {
                if ensure_ascii {
                    format_cpython_float(f, out)?;
                } else {
                    let ryu_num = serde_json::Number::from_f64(f).ok_or_else(|| {
                        BootstrapError::IntegrityViolation {
                            reason: String::from("nombre non fini interdit en JSON canonique"),
                        }
                    })?;
                    out.push_str(&ryu_num.to_string());
                }
            } else {
                return Err(BootstrapError::IntegrityViolation {
                    reason: format!("représentation numérique JSON non supportée : {num}"),
                });
            }
        }
        Value::String(text) => {
            if ensure_ascii {
                write_canonical_ascii_string(text, out);
            } else {
                write_canonical_utf8_string(text, out);
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out, depth + 1, ensure_ascii)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            // Trier explicitement les clés indépendamment d'un éventuel `preserve_order` du workspace.
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
            out.push('{');
            for (idx, (key, val)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if ensure_ascii {
                    write_canonical_ascii_string(key, out);
                } else {
                    write_canonical_utf8_string(key, out);
                }
                out.push(':');
                write_canonical_json(val, out, depth + 1, ensure_ascii)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn extract_shortest_decimal(abs_f: f64) -> Result<(String, i32), BootstrapError> {
    // `serde_json::Number::from_f64` (zmij/ryu) produit la représentation IEEE-754 la plus courte
    // avec arrondi du milieu au pair (identique à CPython `_Py_dg_dtoa`), contrairement à `flt2dec`.
    let abs_num =
        serde_json::Number::from_f64(abs_f).ok_or_else(|| BootstrapError::IntegrityViolation {
            reason: String::from("nombre non fini interdit en JSON canonique"),
        })?;
    let serialized = abs_num.to_string();
    let (mantissa, explicit_exp) = match serialized.split_once('e') {
        Some((m, e)) => (
            m,
            e.parse::<i32>()
                .map_err(|_| BootstrapError::IntegrityViolation {
                    reason: format!("exposant décimal invalide : {e}"),
                })?,
        ),
        None => (serialized.as_str(), 0),
    };

    let mut raw_digits = String::with_capacity(20);
    let mut dot_pos: Option<usize> = None;
    for ch in mantissa.chars() {
        if ch == '.' {
            dot_pos = Some(raw_digits.len());
        } else {
            raw_digits.push(ch);
        }
    }
    let int_digits = dot_pos.unwrap_or(raw_digits.len());
    let first_nz = raw_digits.find(|ch: char| ch != '0').ok_or_else(|| {
        BootstrapError::IntegrityViolation {
            reason: format!("mantisse flottante sans chiffre non nul : {serialized}"),
        }
    })?;
    let sig_slice = raw_digits
        .get(first_nz..)
        .unwrap_or_default()
        .trim_end_matches('0');
    let digits = if sig_slice.is_empty() {
        String::from("0")
    } else {
        sig_slice.to_owned()
    };
    let int_i32 = i32::try_from(int_digits).map_err(|_| BootstrapError::IntegrityViolation {
        reason: String::from("longueur de mantisse flottante hors bornes"),
    })?;
    let nz_i32 = i32::try_from(first_nz).map_err(|_| BootstrapError::IntegrityViolation {
        reason: String::from("indice de mantisse flottante hors bornes"),
    })?;
    Ok((digits, explicit_exp + (int_i32 - nz_i32 - 1)))
}

fn format_cpython_float(f: f64, out: &mut String) -> Result<(), BootstrapError> {
    if !f.is_finite() {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("nombre non fini interdit en JSON canonique"),
        });
    }
    if f == 0.0 {
        out.push_str(if f.is_sign_negative() { "-0.0" } else { "0.0" });
        return Ok(());
    }
    if f.is_sign_negative() {
        out.push('-');
    }

    let (digits, exp10) = extract_shortest_decimal(f.abs())?;
    let Some(first_digit) = digits.chars().next() else {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("mantisse flottante vide"),
        });
    };

    // Règle exacte de CPython (`PyOS_double_to_string` mode `'r'` + `Py_DTSF_ADD_DOT_0`) :
    // notation scientifique si `|x| < 1e-4` (`exp10 < -4`) ou `|x| >= 1e16` (`exp10 >= 16`).
    if !(-4..16).contains(&exp10) {
        out.push(first_digit);
        if let Some(rest) = digits.get(1..)
            && !rest.is_empty()
        {
            out.push('.');
            out.push_str(rest);
        }
        out.push('e');
        out.push(if exp10 >= 0 { '+' } else { '-' });
        let _ = write!(out, "{:02}", exp10.unsigned_abs());
        return Ok(());
    }

    if exp10 < 0 {
        let zero_count = usize::try_from(-1 - exp10).unwrap_or(0);
        out.push_str("0.");
        for _ in 0..zero_count {
            out.push('0');
        }
        out.push_str(&digits);
        return Ok(());
    }

    let decpt = usize::try_from(exp10 + 1).unwrap_or(1);
    if decpt >= digits.len() {
        out.push_str(&digits);
        for _ in 0..(decpt - digits.len()) {
            out.push('0');
        }
        out.push_str(".0");
    } else if let (Some(int_part), Some(frac_part)) = (digits.get(..decpt), digits.get(decpt..)) {
        out.push_str(int_part);
        out.push('.');
        out.push_str(frac_part);
    } else {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("découpage décimal impossible pour flottant : {digits}"),
        });
    }
    Ok(())
}

fn write_canonical_ascii_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || (c as u32) == 0x7f || !c.is_ascii() => {
                let code = c as u32;
                if code <= 0xFFFF {
                    let _ = write!(out, "\\u{code:04x}");
                } else {
                    let adj = code - 0x1_0000;
                    let high = 0xD800 + (adj >> 10);
                    let low = 0xDC00 + (adj & 0x3FF);
                    let _ = write!(out, "\\u{high:04x}\\u{low:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_canonical_utf8_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Sérialise une requête au format JSON ASCII canonique borné par `max_bytes`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la sérialisation échoue ou dépasse `max_bytes`.
pub fn encode_bounded_request_with_limit<T: Serialize>(
    value: &T,
    max_bytes: usize,
) -> Result<Vec<u8>, BootstrapError> {
    let json_val =
        serde_json::to_value(value).map_err(|err| BootstrapError::IntegrityViolation {
            reason: format!("conversion JSON requête impossible : {err}"),
        })?;
    let encoded = canonical_ascii_json_bytes(&json_val)?;
    if encoded.is_empty() || encoded.len() > max_bytes {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "taille de requête hors bornes ({} octets, max {max_bytes})",
                encoded.len()
            ),
        });
    }
    Ok(encoded)
}

/// Sérialise une requête `worker-missions.v2` au format JSON UTF-8 canonique (RFC 8785 /
/// `ensure_ascii=False`) borné par `max_bytes`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la sérialisation échoue ou dépasse `max_bytes`.
pub fn encode_bounded_utf8_request_with_limit<T: Serialize>(
    value: &T,
    max_bytes: usize,
) -> Result<Vec<u8>, BootstrapError> {
    let json_val =
        serde_json::to_value(value).map_err(|err| BootstrapError::IntegrityViolation {
            reason: format!("conversion JSON requête v2 impossible : {err}"),
        })?;
    let encoded = canonical_utf8_json_bytes(&json_val)?;
    if encoded.is_empty() || encoded.len() > max_bytes {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "taille de requête v2 hors bornes ({} octets, max {max_bytes})",
                encoded.len()
            ),
        });
    }
    Ok(encoded)
}

/// Sérialise une requête vers JSON ASCII canonique en appliquant le plafond strict `MAX_REQUEST_BYTES`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la sérialisation échoue ou dépasse `4 KiB`.
pub fn encode_bounded_request<T: Serialize>(value: &T) -> Result<Vec<u8>, BootstrapError> {
    encode_bounded_request_with_limit(value, MAX_REQUEST_BYTES)
}

/// Sérialise une requête `/review-report` vers JSON ASCII canonique borné par `MAX_REVIEW_BYTES` (`64 KiB`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le corps est invalide ou dépasse `64 KiB`.
pub fn encode_bounded_review_report_request(
    req: &WorkerReviewReportRequest,
) -> Result<Vec<u8>, BootstrapError> {
    req.validate()?;
    encode_bounded_request_with_limit(req, MAX_REVIEW_BYTES)
}

/// Décode strictement un manifeste `/fetch` après validation UTF-8, taille et clés uniques.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] en cas de dépassement de taille, d'UTF-8
/// invalide, de clé dupliquée, de champ inconnu ou de contrainte de champ non satisfaite.
pub fn decode_manifest_strict(raw_bytes: &[u8]) -> Result<WorkerMissionManifest, BootstrapError> {
    decode_strict_bounded(raw_bytes, MAX_MANIFEST_BYTES, "manifeste")
}

/// Décode strictement un reçu `/acknowledge` ou `/acknowledgement`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] en cas de dépassement de taille, d'UTF-8
/// invalide, de clé dupliquée, de champ inconnu ou de contrainte de champ non satisfaite.
pub fn decode_receipt_strict(
    raw_bytes: &[u8],
) -> Result<WorkerAcknowledgementReceipt, BootstrapError> {
    decode_strict_bounded(raw_bytes, MAX_RECEIPT_BYTES, "reçu")
}

/// Décode strictement la réponse atomique de `/claim-start`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le corps dépasse `MAX_RECEIPT_BYTES`,
/// contient une clé dupliquée/inconnue ou a un `schema_version` inattendu.
pub fn decode_start_claim_strict(raw_bytes: &[u8]) -> Result<WorkerStartClaim, BootstrapError> {
    let claim: WorkerStartClaim =
        decode_strict_bounded(raw_bytes, MAX_RECEIPT_BYTES, "claim-start")?;
    if claim.schema_version != SCHEMA_START_CLAIM_V1 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version claim-start inattendu '{}' (attendu '{SCHEMA_START_CLAIM_V1}')",
                claim.schema_version
            ),
        });
    }
    Ok(claim)
}

/// Décode strictement la réponse `/review-context` et vérifie `task` + `task_digest`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le corps dépasse `MAX_REVIEW_BYTES`,
/// viole le schéma fermé ou présente un `task_digest` divergent.
pub fn decode_review_context_strict(
    raw_bytes: &[u8],
) -> Result<WorkerReviewContext, BootstrapError> {
    let ctx: WorkerReviewContext =
        decode_strict_bounded(raw_bytes, MAX_REVIEW_BYTES, "review-context")?;
    ctx.validate()?;
    Ok(ctx)
}

/// Décode strictement le reçu durable de `/review-report` ou `/review-report/read`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le corps dépasse `MAX_REVIEW_BYTES`,
/// viole le schéma fermé, n'a pas le statut `WORKER_REVIEW_RECORDED` ou diverge sur `task_digest`.
pub fn decode_review_report_strict(
    raw_bytes: &[u8],
) -> Result<WorkerReviewReportReceipt, BootstrapError> {
    let receipt: WorkerReviewReportReceipt =
        decode_strict_bounded(raw_bytes, MAX_REVIEW_BYTES, "review-report")?;
    if receipt.schema_version != SCHEMA_REVIEW_REPORT_V1 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version review-report inattendu '{}' (attendu '{SCHEMA_REVIEW_REPORT_V1}')",
                receipt.schema_version
            ),
        });
    }
    if receipt.status != STATUS_WORKER_REVIEW_RECORDED {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "statut review-report inattendu '{}' (attendu '{STATUS_WORKER_REVIEW_RECORDED}')",
                receipt.status
            ),
        });
    }
    receipt.context.validate()?;
    validate_report_markdown(&receipt.report_markdown)?;
    Ok(receipt)
}

/// Décode strictement un corps d'erreur `aifm.worker-mission-error.v1`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le corps dépasse `MAX_REQUEST_BYTES`
/// ou viole le schéma fermé d'erreur.
pub fn decode_error_strict(raw_bytes: &[u8]) -> Result<WorkerMissionError, BootstrapError> {
    let err: WorkerMissionError = decode_strict_bounded(raw_bytes, MAX_REQUEST_BYTES, "erreur")?;
    if err.schema_version != SCHEMA_ERROR_V1 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version erreur inattendu '{}' (attendu '{SCHEMA_ERROR_V1}')",
                err.schema_version
            ),
        });
    }
    Ok(err)
}

/// Vérifie qu'un en-tête SHA-256 (`sha256:<64hex>`) correspond au SHA-256 exact de `raw_bytes`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si l'en-tête est absent, ambigu, mal formé ou
/// ne correspond pas aux octets reçus.
pub fn verify_sha256_header(
    header_name: &str,
    header_values: &[&str],
    raw_bytes: &[u8],
) -> Result<String, BootstrapError> {
    let [raw_header] = header_values else {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "en-tête {header_name} requis exactement une fois ({} occurrences)",
                header_values.len()
            ),
        });
    };
    parse_prefixed_sha256(raw_header).map_err(|reason| BootstrapError::IntegrityViolation {
        reason: format!("en-tête {header_name} invalide : {reason}"),
    })?;
    let expected = prefixed_sha256(raw_bytes);
    if *raw_header != expected {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "digest {header_name} divergent : en-tête {raw_header}, calculé {expected}"
            ),
        });
    }
    Ok(expected)
}

/// Calcule l'empreinte `sha256:<64hex>` d'une tranche d'octets bruts.
#[must_use]
pub fn prefixed_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Valide un UUID canonique minuscule `8-4-4-4-12`.
///
/// # Errors
/// Retourne une description statique si la chaîne n'est pas un UUID canonique minuscule.
pub fn parse_canonical_uuid(raw: &str) -> Result<Uuid, &'static str> {
    let parsed = Uuid::parse_str(raw).map_err(|_| "UUID invalide")?;
    if parsed.hyphenated().to_string() != raw {
        return Err("l'UUID doit être canonique et en minuscules");
    }
    Ok(parsed)
}

/// Valide un digest `sha256:<64 hexadécimaux minuscules>`.
///
/// # Errors
/// Retourne une description statique si le format `sha256:<64hex>` est violé.
pub fn parse_prefixed_sha256(raw: &str) -> Result<Sha256Digest, &'static str> {
    let hex_part = raw
        .strip_prefix("sha256:")
        .ok_or("le digest doit commencer par 'sha256:'")?;
    if hex_part.len() != 64
        || !hex_part
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("le digest sha256 doit contenir exactement 64 hexadécimaux minuscules");
    }
    Sha256Digest::parse_hex(hex_part).map_err(|_| "digest sha256 invalide")
}

/// Valide un SHA de révision Git sur 40 hexadécimaux minuscules (`[0-9a-f]{40}`).
///
/// # Errors
/// Retourne une description statique si la chaîne n'a pas 40 hexadécimaux minuscules.
pub fn validate_git_revision_40(raw: &str) -> Result<(), &'static str> {
    if raw.len() != 40
        || !raw
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("unleash_revision doit comporter exactement 40 hexadécimaux minuscules");
    }
    Ok(())
}

/// Valide un identifiant logique de workflow (`[a-z0-9][a-z0-9._-]{0,127}`).
///
/// # Errors
/// Retourne une description statique si le nom de workflow sort de la grammaire fermée.
pub fn validate_workflow_name(raw: &str) -> Result<(), &'static str> {
    let mut bytes = raw.bytes();
    let Some(first) = bytes.next() else {
        return Err("nom de workflow vide");
    };
    if raw.len() > 128 || !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err("nom de workflow hors grammaire [a-z0-9][a-z0-9._-]{0,127}");
    }
    if !bytes
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("nom de workflow hors grammaire [a-z0-9][a-z0-9._-]{0,127}");
    }
    Ok(())
}

/// Valide une référence de ticket fermée sans espace (`^[!-~]{1,128}$`).
///
/// # Errors
/// Retourne une description statique si la référence est vide, dépasse `128` octets ou contient un
/// caractère hors ASCII imprimable visible (`0x21..=0x7E`).
pub fn validate_ticket_ref(raw: &str) -> Result<(), &'static str> {
    if raw.is_empty() || raw.len() > 128 || !raw.bytes().all(|byte| matches!(byte, 0x21..=0x7e)) {
        return Err("ticket_ref doit comporter entre 1 et 128 octets ASCII visibles [!-~]");
    }
    Ok(())
}

pub(crate) const fn is_python_whitespace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{001C}'..='\u{001F}')
}

/// Valide un nom de profil egress fermé (`[a-z0-9][a-z0-9._-]{0,127}`).
///
/// # Errors
/// Retourne une description statique si la valeur sort de la grammaire fermée.
pub fn validate_egress_profile(raw: &str) -> Result<(), &'static str> {
    validate_workflow_name(raw)
        .map_err(|_| "egress_profile hors grammaire [a-z0-9][a-z0-9._-]{0,127}")
}

/// Valide `report_markdown` selon `review_report.py::validate_report` : non blanc et taille JSON
/// ASCII canonique `<= 32 768` octets.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la chaîne est vide/blanche ou dépasse le
/// plafond JSON ASCII canonique (`MAX_REVIEW_MARKDOWN_JSON_BYTES`).
pub fn validate_report_markdown(raw: &str) -> Result<(), BootstrapError> {
    if raw.chars().all(is_python_whitespace) {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("report_markdown ne peut pas être vide ou uniquement blanc"),
        });
    }
    let encoded_len = canonical_ascii_json_bytes(&Value::String(raw.to_owned()))?.len();
    if encoded_len > MAX_REVIEW_MARKDOWN_JSON_BYTES {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "report_markdown dépasse {MAX_REVIEW_MARKDOWN_JSON_BYTES} octets JSON ASCII canoniques \
                 ({encoded_len} octets)"
            ),
        });
    }
    Ok(())
}

pub(crate) fn decode_strict_bounded<T>(
    raw_bytes: &[u8],
    max_bytes: usize,
    label: &str,
) -> Result<T, BootstrapError>
where
    for<'de> T: Deserialize<'de>,
{
    if raw_bytes.is_empty() || raw_bytes.len() > max_bytes {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "taille du {label} hors bornes ({} octets, max {max_bytes})",
                raw_bytes.len()
            ),
        });
    }
    let text =
        std::str::from_utf8(raw_bytes).map_err(|err| BootstrapError::IntegrityViolation {
            reason: format!("corps {label} non UTF-8 : {err}"),
        })?;
    from_json_str_strict(text).map_err(|err| BootstrapError::IntegrityViolation {
        reason: format!("décodage strict du {label} échoué : {err}"),
    })
}

pub(crate) fn deserialize_canonical_uuid<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    parse_canonical_uuid(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

pub(crate) fn deserialize_prefixed_sha256<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    parse_prefixed_sha256(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

pub(crate) fn deserialize_git_revision_40<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_git_revision_40(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

pub(crate) fn deserialize_positive_i64<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: Deserializer<'de>,
{
    let val = i64::deserialize(deserializer)?;
    if val < 1 {
        return Err(de::Error::custom("entier positif attendu (>= 1)"));
    }
    Ok(val)
}

fn deserialize_positive_u32<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    let val = u32::deserialize(deserializer)?;
    if val < 1 {
        return Err(de::Error::custom("version locale positive attendue (>= 1)"));
    }
    Ok(val)
}

pub(crate) fn deserialize_workflow_name<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_workflow_name(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_publisher<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    let char_len = raw.chars().count();
    if char_len == 0 || char_len > 256 {
        return Err(de::Error::custom(
            "published_by doit contenir entre 1 et 256 caractères",
        ));
    }
    Ok(raw)
}

fn deserialize_published_visibility<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    if raw != "published" {
        return Err(de::Error::custom("visibility doit valoir 'published'"));
    }
    Ok(raw)
}

fn deserialize_scope_pair<'de, D>(deserializer: D) -> Result<[String; 2], D::Error>
where
    D: Deserializer<'de>,
{
    let pair = <[String; 2]>::deserialize(deserializer)?;
    for item in &pair {
        parse_canonical_uuid(item).map_err(de::Error::custom)?;
    }
    Ok(pair)
}

pub(crate) fn deserialize_non_blank_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    let char_len = raw.chars().count();
    if char_len == 0 || char_len > 256 || raw.chars().all(is_python_whitespace) {
        return Err(de::Error::custom(
            "identifiant non vide d'au plus 256 caractères attendu",
        ));
    }
    Ok(raw)
}

fn deserialize_optional_egress_profile<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    if let Some(ref raw) = opt {
        validate_egress_profile(raw).map_err(de::Error::custom)?;
    }
    Ok(opt)
}

fn deserialize_workload_identity_field<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    let char_len = raw.chars().count();
    if char_len == 0 || char_len > 512 {
        return Err(de::Error::custom(
            "issuer et subject doivent contenir entre 1 et 512 caractères",
        ));
    }
    Ok(raw)
}

fn deserialize_ticket_ref<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_ticket_ref(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_review_task_text<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    let char_len = raw.chars().count();
    if char_len == 0 || char_len > 2_048 {
        return Err(de::Error::custom(
            "agent_role et objective doivent contenir entre 1 et 2048 caractères",
        ));
    }
    Ok(raw)
}

fn deserialize_review_task_items<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let items = Vec::<String>::deserialize(deserializer)?;
    if items.is_empty() || items.len() > 64 {
        return Err(de::Error::custom(
            "inputs et tools doivent contenir entre 1 et 64 éléments",
        ));
    }
    for item in &items {
        let char_len = item.chars().count();
        if char_len == 0 || char_len > 512 {
            return Err(de::Error::custom(
                "chaque entrée de inputs/tools doit contenir entre 1 et 512 caractères",
            ));
        }
    }
    Ok(items)
}

fn deserialize_non_empty_limits<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, Value>, D::Error>
where
    D: Deserializer<'de>,
{
    let map = BTreeMap::<String, Value>::deserialize(deserializer)?;
    if map.is_empty() {
        return Err(de::Error::custom(
            "review-context.task.limits doit être un objet JSON non vide",
        ));
    }
    Ok(map)
}

fn deserialize_report_markdown<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_report_markdown(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_WORKFLOW: &str = "{\n  \"schema_version\": \"unleash.workflow.v1.1\",\n  \"workflow_id\": \"abc\",\n  \"version\": 1,\n  \"name\": \"Fixture abc\",\n  \"description\": \"Definition locale sans execution\",\n  \"model_policy\": \"forbidden\",\n  \"bindings\": {},\n  \"budget\": {\n    \"max_duration_seconds\": 60,\n    \"max_step_activations\": 1,\n    \"max_llm_calls\": 0,\n    \"max_output_tokens\": 0,\n    \"max_cost_microusd\": 0,\n    \"max_agent_executions\": 0,\n    \"max_concurrent_action_executions\": 0\n  },\n  \"body\": {\n    \"id\": \"root\",\n    \"kind\": \"fail\",\n    \"code\": \"FIXTURE_FAIL\",\n    \"message\": \"Fin locale de fixture\"\n  },\n  \"completion\": {\n    \"success_when\": {\n      \"op\": \"exists\",\n      \"path\": \"/results/root/status\"\n    }\n  }\n}";
    const FIXTURE_RAW_DIGEST: &str =
        "sha256:47b8b4ac6ba49097d669aaa4856c7ca886422b8797260c3da623cf1411b47e73";

    #[test]
    fn manifest_decodes_and_verifies_exact_fixture_bytes() {
        let encoded = BASE64_STANDARD.encode(FIXTURE_WORKFLOW.as_bytes());
        let raw = serde_json::json!({
            "schema_version": SCHEMA_MANIFEST_V1,
            "mission": {
                "mission_id": "11111111-1111-4111-8111-111111111111",
                "tenant_id": "00000001-abcd-4abc-8123-000000000001",
                "project_id": "00000002-abcd-4abc-8123-000000000001",
                "run_id": "00000003-abcd-4abc-8123-000000000001",
                "attempt_id": "22222222-2222-4222-8222-222222222222",
                "generation": 1,
                "workflow": "abc",
                "revision": 7,
                "installation_id": "00000004-abcd-4abc-8123-000000000001",
                "policy_digest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "image_digest": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "expires_at": 1_893_456_000
            },
            "workflow": {
                "name": "abc",
                "revision": 7,
                "digest": FIXTURE_RAW_DIGEST,
                "content_base64": encoded,
                "published_by": "00000008-abcd-4abc-8123-000000000001"
            },
            "admission_id": "44444444-4444-4444-8444-444444444444"
        })
        .to_string();

        let manifest = decode_manifest_strict(raw.as_bytes()).expect("valid manifest");
        let (decoded, digest) = manifest
            .decode_and_verify_workflow_utf8()
            .expect("valid base64 and digest");
        assert_eq!(decoded, FIXTURE_WORKFLOW);
        assert_eq!(digest.as_prefixed_str(), FIXTURE_RAW_DIGEST);
    }

    #[test]
    fn duplicate_keys_and_unknown_fields_are_rejected() {
        let dup_json = br#"{"schema_version":"aifm.worker-mission-error.v1","code":"INVALID_REQUEST","code":"OTHER","retryable":false}"#;
        let err = decode_error_strict(dup_json).unwrap_err();
        assert!(matches!(err, BootstrapError::IntegrityViolation { .. }));

        let extra_json = br#"{"schema_version":"aifm.worker-mission-error.v1","code":"INVALID_REQUEST","retryable":false,"extra":1}"#;
        let err = decode_error_strict(extra_json).unwrap_err();
        assert!(matches!(err, BootstrapError::IntegrityViolation { .. }));
    }

    #[test]
    fn m16_followup_cdr_receipt_and_page_are_distinct() {
        let png = BASE64_STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")
            .unwrap();
        let id = "11111111-1111-4111-8111-111111111111";
        let hash = prefixed_sha256(&png);
        let mut bundle: WorkflowExecutionBundleV1 = serde_json::from_value(serde_json::json!({
            "schema_version": SCHEMA_WORKFLOW_EXECUTION_V1, "event_uid": id,
            "trigger_id": "22222222-2222-4222-8222-222222222222",
            "workflow_sha256": FIXTURE_RAW_DIGEST, "trust_mode": "untrusted",
            "attachments": [{
                "attachment_id": id, "filename": "sample.pdf", "detected_mime": "application/pdf",
                "trust_mode": "untrusted", "cdr_status": "SANITIZED", "sanitized_pages_count": 1,
                "sanitized_pages": [{
                    "page_number": 1, "mime": "image/png", "sha256": hash,
                    "width": 1, "height": 1, "size_bytes": png.len()
                }]
            }],
            "c14_relay": {"endpoint": "/internal/v1/worker-missions/llm-relay", "zero_secret": true},
            "guardport": {"version": "v1.1", "require_approval_for_external_effects": true, "mfa_acr": "urn:ovpt:loa:2"}
        })).unwrap();
        bundle.validate().unwrap();
        let body = serde_json::to_vec(&serde_json::json!({
            "schema_version": SCHEMA_ATTACHMENT_PAGE_RESPONSE_V1, "attachment_id": id, "page_number": 1,
            "mime": "image/png", "sha256": hash, "width": 1, "height": 1, "content_base64": BASE64_STANDARD.encode(&png)
        })).unwrap();
        let receipt = prefixed_sha256(&body);
        verify_sha256_header(HEADER_RECEIPT_SHA256, &[receipt.as_str()], &body).unwrap();
        assert!(verify_sha256_header(HEADER_RECEIPT_SHA256, &[hash.as_str()], &body).is_err());
        let page = decode_webhook_attachment_page_strict(&body).unwrap();
        assert_eq!(page.decode_and_verify_png(&bundle).unwrap(), png);
        bundle
            .attachments
            .first_mut()
            .unwrap()
            .sanitized_pages
            .first_mut()
            .unwrap()
            .sha256 = prefixed_sha256(b"another page");
        assert!(page.decode_and_verify_png(&bundle).is_err());
    }

    #[test]
    fn sha256_header_rejects_missing_multiple_or_mismatched() {
        let body = br#"{"ok":true}"#;
        let expected = prefixed_sha256(body);
        assert_eq!(
            verify_sha256_header(HEADER_MANIFEST_SHA256, &[expected.as_str()], body).unwrap(),
            expected
        );
        assert!(verify_sha256_header(HEADER_MANIFEST_SHA256, &[], body).is_err());
        assert!(
            verify_sha256_header(
                HEADER_MANIFEST_SHA256,
                &[expected.as_str(), expected.as_str()],
                body
            )
            .is_err()
        );
        let tampered = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
        assert!(verify_sha256_header(HEADER_MANIFEST_SHA256, &[tampered], body).is_err());
    }

    #[test]
    fn base64_rejects_unpadded_and_non_canonical_trailing_bits() {
        let two_bytes = b"{}";
        let digest = prefixed_sha256(two_bytes);
        let build_manifest = |b64: &str| {
            serde_json::json!({
                "schema_version": SCHEMA_MANIFEST_V1,
                "mission": {
                    "mission_id": "11111111-1111-4111-8111-111111111111",
                    "tenant_id": "00000001-abcd-4abc-8123-000000000001",
                    "project_id": "00000002-abcd-4abc-8123-000000000001",
                    "run_id": "00000003-abcd-4abc-8123-000000000001",
                    "attempt_id": "22222222-2222-4222-8222-222222222222",
                    "generation": 1,
                    "workflow": "abc",
                    "revision": 7,
                    "installation_id": "00000004-abcd-4abc-8123-000000000001",
                    "policy_digest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "image_digest": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "expires_at": 1_893_456_000
                },
                "workflow": {
                    "name": "abc",
                    "revision": 7,
                    "digest": digest,
                    "content_base64": b64,
                    "published_by": "00000008-abcd-4abc-8123-000000000001"
                },
                "admission_id": "44444444-4444-4444-8444-444444444444"
            })
            .to_string()
        };

        let valid = decode_manifest_strict(build_manifest("e30=").as_bytes()).unwrap();
        assert_eq!(valid.decode_and_verify_workflow_utf8().unwrap().0, "{}");

        // Sans padding `=` -> refusé.
        let unpadded = decode_manifest_strict(build_manifest("e30").as_bytes()).unwrap();
        assert!(matches!(
            unpadded.decode_and_verify_workflow_utf8().unwrap_err(),
            BootstrapError::IntegrityViolation { .. }
        ));

        // Bits de queue non canoniques (`e31=` au lieu de `e30=`) -> refusé.
        let non_canonical = decode_manifest_strict(build_manifest("e31=").as_bytes()).unwrap();
        assert!(matches!(
            non_canonical.decode_and_verify_workflow_utf8().unwrap_err(),
            BootstrapError::IntegrityViolation { .. }
        ));
    }

    #[test]
    fn workload_identity_rejects_empty_or_overlong_issuer_and_subject() {
        let base_identity = |issuer: &str, subject: &str| {
            serde_json::json!({
                "issuer": issuer,
                "subject": subject,
                "tenant_id": "00000001-abcd-4abc-8123-000000000001",
                "installation_id": "00000004-abcd-4abc-8123-000000000001",
                "instance_id": "pod-one"
            })
        };

        assert!(
            serde_json::from_value::<VerifiedWorkloadIdentity>(base_identity(
                &"i".repeat(512),
                &"s".repeat(512),
            ))
            .is_ok()
        );
        assert!(
            serde_json::from_value::<VerifiedWorkloadIdentity>(base_identity(
                "",
                "system:serviceaccount:ns:sa",
            ))
            .is_err()
        );
        assert!(
            serde_json::from_value::<VerifiedWorkloadIdentity>(base_identity(
                "https://issuer.example.invalid",
                "",
            ))
            .is_err()
        );
        assert!(
            serde_json::from_value::<VerifiedWorkloadIdentity>(base_identity(
                &"i".repeat(513),
                "system:serviceaccount:ns:sa",
            ))
            .is_err()
        );
        assert!(
            serde_json::from_value::<VerifiedWorkloadIdentity>(base_identity(
                "https://issuer.example.invalid",
                &"s".repeat(513),
            ))
            .is_err()
        );
    }

    #[test]
    fn multibyte_unicode_ids_enforce_256_chars_not_256_bytes() {
        let encoded = BASE64_STANDARD.encode(FIXTURE_WORKFLOW.as_bytes());
        let unicode_200 = "é".repeat(200);
        let unicode_256 = "é".repeat(256);
        let unicode_257 = "é".repeat(257);

        let build_manifest = |published_by: &str| {
            serde_json::json!({
                "schema_version": SCHEMA_MANIFEST_V1,
                "mission": {
                    "mission_id": "11111111-1111-4111-8111-111111111111",
                    "tenant_id": "00000001-abcd-4abc-8123-000000000001",
                    "project_id": "00000002-abcd-4abc-8123-000000000001",
                    "run_id": "00000003-abcd-4abc-8123-000000000001",
                    "attempt_id": "22222222-2222-4222-8222-222222222222",
                    "generation": 1,
                    "workflow": "abc",
                    "revision": 7,
                    "installation_id": "00000004-abcd-4abc-8123-000000000001",
                    "policy_digest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "image_digest": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "expires_at": 1_893_456_000
                },
                "workflow": {
                    "name": "abc",
                    "revision": 7,
                    "digest": FIXTURE_RAW_DIGEST,
                    "content_base64": encoded,
                    "published_by": published_by
                },
                "admission_id": "44444444-4444-4444-8444-444444444444"
            })
            .to_string()
        };

        assert!(decode_manifest_strict(build_manifest(&unicode_200).as_bytes()).is_ok());
        assert!(decode_manifest_strict(build_manifest(&unicode_256).as_bytes()).is_ok());
        assert!(decode_manifest_strict(build_manifest(&unicode_257).as_bytes()).is_err());

        let build_identity = |instance_id: &str| {
            serde_json::json!({
                "issuer": "https://issuer.example.invalid",
                "subject": "system:serviceaccount:ns:sa",
                "tenant_id": "00000001-abcd-4abc-8123-000000000001",
                "installation_id": "00000004-abcd-4abc-8123-000000000001",
                "instance_id": instance_id
            })
        };
        assert!(
            serde_json::from_value::<VerifiedWorkloadIdentity>(build_identity(&unicode_200))
                .is_ok()
        );
        assert!(
            serde_json::from_value::<VerifiedWorkloadIdentity>(build_identity(&unicode_256))
                .is_ok()
        );
        assert!(
            serde_json::from_value::<VerifiedWorkloadIdentity>(build_identity(&unicode_257))
                .is_err()
        );
    }

    #[test]
    fn canonical_ascii_json_matches_python_and_enforces_markdown_and_task_bounds() {
        let sample = serde_json::json!({
            "b": 1,
            "a": {
                "z": true,
                "m": [null, 42, -7]
            }
        });
        assert_eq!(
            std::str::from_utf8(&canonical_ascii_json_bytes(&sample).unwrap()).unwrap(),
            r#"{"a":{"m":[null,42,-7],"z":true},"b":1}"#
        );

        let tricky = Value::String(String::from("hello\"\\/\x08\x0c\n\r\t\x00\x1f\x7fé😀<>"));
        assert_eq!(
            std::str::from_utf8(&canonical_ascii_json_bytes(&tricky).unwrap()).unwrap(),
            r#""hello\"\\/\b\f\n\r\t\u0000\u001f\u007f\u00e9\ud83d\ude00<>""#
        );

        assert!(validate_report_markdown(&"x".repeat(32_766)).is_ok());
        assert!(validate_report_markdown(&"x".repeat(32_767)).is_err());
        assert!(validate_report_markdown(&"é".repeat(5_461)).is_ok());
        assert!(validate_report_markdown(&"é".repeat(5_462)).is_err());
        assert!(validate_report_markdown("  \n\t").is_err());
    }

    #[test]
    fn tranche2_start_claim_and_review_context_codecs_validate_bounds_and_task_digest() {
        let m = Uuid::from_u128(0x1111);
        let a = Uuid::from_u128(0x2222);
        let ack = Uuid::from_u128(0x3333);
        let claim = Uuid::from_u128(0x4444);

        let claim_req = WorkerStartClaimRequest::new(m, a, ack, claim);
        assert!(encode_bounded_request(&claim_req).is_ok());

        let claim_resp_bytes = serde_json::json!({
            "schema_version": SCHEMA_START_CLAIM_V1,
            "mission_id": m.hyphenated().to_string(),
            "attempt_id": a.hyphenated().to_string(),
            "acknowledgement_id": ack.hyphenated().to_string(),
            "claim_id": claim.hyphenated().to_string(),
            "disposition": "emit_once"
        })
        .to_string();
        let decoded_claim = decode_start_claim_strict(claim_resp_bytes.as_bytes()).unwrap();
        assert_eq!(decoded_claim.disposition, StartClaimDisposition::EmitOnce);

        let task = WorkerReviewTask {
            agent_role: String::from("reviewer"),
            objective: String::from("Review commit é"),
            inputs: vec![String::from("commit")],
            tools: vec![String::from("read")],
            limits: BTreeMap::from([(String::from("network"), Value::Bool(false))]),
        };
        let task_digest = task.canonical_ascii_digest().unwrap();
        let commit = "a".repeat(40);
        let ctx_val = serde_json::json!({
            "schema_version": SCHEMA_REVIEW_CONTEXT_V1,
            "mission_id": m.hyphenated().to_string(),
            "attempt_id": a.hyphenated().to_string(),
            "run_id": Uuid::from_u128(0x6666).hyphenated().to_string(),
            "generation": 1,
            "tenant_id": Uuid::from_u128(0x7777).hyphenated().to_string(),
            "project_id": Uuid::from_u128(0x8888).hyphenated().to_string(),
            "installation_id": Uuid::from_u128(0x9999).hyphenated().to_string(),
            "workflow_id": "abc",
            "revision": 7,
            "workflow_digest": format!("sha256:{}", "c".repeat(64)),
            "policy_digest": format!("sha256:{}", "d".repeat(64)),
            "expires_at": 1_893_456_000,
            "admission_id": Uuid::from_u128(0xAAAA).hyphenated().to_string(),
            "dispatch_operation_id": Uuid::from_u128(0xBBBB).hyphenated().to_string(),
            "ticket_ref": "AIFM-023",
            "source_commit": commit,
            "acknowledgement_id": ack.hyphenated().to_string(),
            "claim_id": claim.hyphenated().to_string(),
            "task": serde_json::to_value(&task).unwrap(),
            "task_digest": task_digest,
        });
        let ctx_bytes = canonical_ascii_json_bytes(&ctx_val).unwrap();
        let ctx = decode_review_context_strict(&ctx_bytes).unwrap();
        assert_eq!(ctx.ticket_ref, "AIFM-023");

        let mut bad_digest_val = ctx_val;
        bad_digest_val.as_object_mut().unwrap().insert(
            String::from("task_digest"),
            Value::String(format!("sha256:{}", "0".repeat(64))),
        );
        assert!(matches!(
            decode_review_context_strict(&canonical_ascii_json_bytes(&bad_digest_val).unwrap())
                .unwrap_err(),
            BootstrapError::IntegrityViolation { .. }
        ));
    }

    #[test]
    fn tranche2_review_report_and_error_codecs_validate_round_trip() {
        let m = Uuid::from_u128(0x1111);
        let a = Uuid::from_u128(0x2222);
        let ack = Uuid::from_u128(0x3333);
        let claim = Uuid::from_u128(0x4444);
        let report_id = Uuid::from_u128(0x5555);
        let commit = "a".repeat(40);
        let task = WorkerReviewTask {
            agent_role: String::from("reviewer"),
            objective: String::from("Review commit é"),
            inputs: vec![String::from("commit")],
            tools: vec![String::from("read")],
            limits: BTreeMap::from([(String::from("network"), Value::Bool(false))]),
        };
        let ctx_val = serde_json::json!({
            "schema_version": SCHEMA_REVIEW_CONTEXT_V1,
            "mission_id": m.hyphenated().to_string(),
            "attempt_id": a.hyphenated().to_string(),
            "run_id": Uuid::from_u128(0x6666).hyphenated().to_string(),
            "generation": 1,
            "tenant_id": Uuid::from_u128(0x7777).hyphenated().to_string(),
            "project_id": Uuid::from_u128(0x8888).hyphenated().to_string(),
            "installation_id": Uuid::from_u128(0x9999).hyphenated().to_string(),
            "workflow_id": "abc",
            "revision": 7,
            "workflow_digest": format!("sha256:{}", "c".repeat(64)),
            "policy_digest": format!("sha256:{}", "d".repeat(64)),
            "expires_at": 1_893_456_000,
            "admission_id": Uuid::from_u128(0xAAAA).hyphenated().to_string(),
            "dispatch_operation_id": Uuid::from_u128(0xBBBB).hyphenated().to_string(),
            "ticket_ref": "AIFM-023",
            "source_commit": commit,
            "acknowledgement_id": ack.hyphenated().to_string(),
            "claim_id": claim.hyphenated().to_string(),
            "task": serde_json::to_value(&task).unwrap(),
            "task_digest": task.canonical_ascii_digest().unwrap(),
        });

        let rep_req = WorkerReviewReportRequest::new(
            m,
            a,
            ack,
            claim,
            report_id,
            String::from("AIFM-023"),
            commit,
            String::from("# Revue\nOK."),
        )
        .unwrap();
        assert!(encode_bounded_review_report_request(&rep_req).is_ok());

        let rep_resp_val = serde_json::json!({
            "schema_version": SCHEMA_REVIEW_REPORT_V1,
            "status": STATUS_WORKER_REVIEW_RECORDED,
            "context": ctx_val,
            "acknowledgement_id": ack.hyphenated().to_string(),
            "claim_id": claim.hyphenated().to_string(),
            "report_id": report_id.hyphenated().to_string(),
            "step_id": m.hyphenated().to_string(),
            "report_markdown": "# Revue\nOK.",
        });
        let rep = decode_review_report_strict(&canonical_ascii_json_bytes(&rep_resp_val).unwrap())
            .unwrap();
        assert_eq!(rep.report_id, report_id.hyphenated().to_string());

        for (variant, expected_code) in [
            (AifmErrorCode::InvalidRequest, "INVALID_REQUEST"),
            (AifmErrorCode::MissionNotAdmitted, "MISSION_NOT_ADMITTED"),
            (AifmErrorCode::NotFound, "NOT_FOUND"),
            (AifmErrorCode::MethodNotAllowed, "METHOD_NOT_ALLOWED"),
            (
                AifmErrorCode::AcknowledgementConflict,
                ERR_ACKNOWLEDGEMENT_CONFLICT,
            ),
            (AifmErrorCode::StartClaimConflict, ERR_START_CLAIM_CONFLICT),
            (
                AifmErrorCode::ReviewReportNotRecorded,
                ERR_REVIEW_REPORT_NOT_RECORDED,
            ),
            (
                AifmErrorCode::ReviewReportConflict,
                ERR_REVIEW_REPORT_CONFLICT,
            ),
            (AifmErrorCode::BodyTooLarge, "BODY_TOO_LARGE"),
            (
                AifmErrorCode::UnsupportedMediaType,
                "UNSUPPORTED_MEDIA_TYPE",
            ),
            (AifmErrorCode::MissionUnavailable, "MISSION_UNAVAILABLE"),
        ] {
            let err_json = serde_json::json!({
                "schema_version": SCHEMA_ERROR_V1,
                "code": expected_code,
                "retryable": variant == AifmErrorCode::MissionUnavailable,
            })
            .to_string();
            let decoded = decode_error_strict(err_json.as_bytes()).unwrap();
            assert_eq!(decoded.code, variant);
            assert_eq!(decoded.code.as_str(), expected_code);
        }
    }

    #[test]
    fn canonical_ascii_json_matches_cpython_float_and_int_matrix() {
        let cases: &[(&str, &str)] = &[
            ("0.0", "0.0"),
            ("-0.0", "-0.0"),
            ("1.0", "1.0"),
            ("-1.0", "-1.0"),
            ("0.0001", "0.0001"),
            ("0.00009999999999999999", "9.999999999999999e-05"),
            ("1e-4", "0.0001"),
            ("1e-5", "1e-05"),
            ("1e-7", "1e-07"),
            ("1e-10", "1e-10"),
            ("1e15", "1000000000000000.0"),
            ("999999999999999.0", "999999999999999.0"),
            ("9999999999999998.0", "9999999999999998.0"),
            ("1e16", "1e+16"),
            ("1e20", "1e+20"),
            ("1.5e-7", "1.5e-07"),
            ("-3.141592653589793", "-3.141592653589793"),
            ("1.23456789e+100", "1.23456789e+100"),
            ("5e-324", "5e-324"),
            ("1.7976931348623157e+308", "1.7976931348623157e+308"),
            ("999999999999998.25", "999999999999998.2"),
            ("0.0000000298023223876953125", "2.9802322387695312e-08"),
            ("-949656766633959.25", "-949656766633959.2"),
            ("0", "0"),
            ("-1", "-1"),
            ("9223372036854775807", "9223372036854775807"),
            ("-9223372036854775808", "-9223372036854775808"),
            ("18446744073709551615", "18446744073709551615"),
        ];
        for (input_json, expected_python) in cases {
            let val: Value = serde_json::from_str(input_json).unwrap();
            let got = String::from_utf8(canonical_ascii_json_bytes(&val).unwrap()).unwrap();
            assert_eq!(got, *expected_python, "input={input_json}");
        }

        let task_json = r#"{
            "agent_role": "code_reviewer",
            "objective": "Examiner le commit epingle avec limites flottantes Python",
            "inputs": ["git_diff"],
            "tools": ["git_show"],
            "limits": {
                "small": 1e-7,
                "big": 1e20,
                "neg_zero": -0.0,
                "threshold_low": 0.00009999999999999999,
                "threshold_high": 1e16,
                "tiny_subnormal": 5e-324,
                "network": false,
                "max_duration_secs": 120
            }
        }"#;
        let task: WorkerReviewTask = from_json_str_strict(task_json).unwrap();
        assert_eq!(
            task.canonical_ascii_digest().unwrap(),
            "sha256:3235607939c1a231831f3edf1608c8591f9e592d95cc135c3d909b1154902fc1"
        );
    }

    #[test]
    fn error_decoder_rejects_unknown_error_code_outside_11_contract_codes() {
        for bad_code in ["GATEWAY_DISABLED", "UNKNOWN_CODE", ""] {
            let payload = serde_json::json!({
                "schema_version": SCHEMA_ERROR_V1,
                "code": bad_code,
                "retryable": false,
            })
            .to_string();
            assert!(
                matches!(
                    decode_error_strict(payload.as_bytes()),
                    Err(BootstrapError::IntegrityViolation { .. })
                ),
                "code hors contrat '{bad_code}' doit être rejeté"
            );
        }
    }

    #[test]
    fn python_whitespace_rejects_ascii_group_separators_001c_to_001f() {
        for ws in [
            "\u{001c}",
            "\u{001d}",
            "\u{001e}",
            "\u{001f}",
            " \u{001c}\u{001d}\u{001e}\u{001f}\n",
        ] {
            assert!(
                validate_report_markdown(ws).is_err(),
                "validate_report_markdown doit refuser séparateur Python {ws:?}"
            );
            let identity = serde_json::json!({
                "issuer": "https://issuer.example.invalid",
                "subject": "system:serviceaccount:ns:sa",
                "tenant_id": "00000001-abcd-4abc-8123-000000000001",
                "installation_id": "00000004-abcd-4abc-8123-000000000001",
                "instance_id": ws,
            });
            assert!(
                serde_json::from_value::<VerifiedWorkloadIdentity>(identity).is_err(),
                "instance_id composé de {ws:?} doit être refusé"
            );
        }
    }
}
