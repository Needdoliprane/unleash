// SPDX-License-Identifier: Apache-2.0
//! Structures wire fermées `worker-missions.v2` (`ADR-25`, `AIFM-031`) alignées 1:1 sur
//! `ovpt-aifm/infra/orchestration/worker-missions-v2.openapi.yaml` :
//! relais LLM `C14` Zero-Secret (unifié avec `unleash-model-router::aifm_relay`), artefacts
//! structurés `C07`, événements bornés `C12/C21`, checkpoint/reprise `GuardPort v1.1 (approval_v1)`
//! et exécution Tool Proxy `C15`.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::DateTime;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unleash_model_router::aifm_relay::{is_canonical_lowercase_uuid, is_valid_step_or_provider_id};
use unleash_platform::redact_url_for_audit;
use unleash_protocol::from_json_str_strict;
use url::Url;
use uuid::Uuid;

pub use unleash_model_router::aifm_relay::{
    AifmLlmRelayRequest, AifmLlmRelayResponse, AifmV2ErrorResponse, HEADER_CORRELATION_ID,
    HEADER_IDEMPOTENCY_KEY, HEADER_OVPT_WORKSPACE_ID, HEADER_REQUEST_DIGEST,
    HEADER_REQUEST_DIGEST_MODE, LlmRelayAccountingStatus, LlmRelayCapability, LlmRelayEgressClass,
    MAX_RELAY_OUTPUT_TOKENS as MAX_LLM_OUTPUT_TOKENS,
    MAX_RELAY_REQUEST_BYTES as MAX_LLM_RELAY_REQUEST_BYTES,
    MAX_RELAY_RESPONSE_BYTES as MAX_LLM_RELAY_RESPONSE_BYTES, REQUEST_DIGEST_MODE_RAW_BYTES_V1,
    SCHEMA_LLM_RELAY_REQUEST_V2, SCHEMA_LLM_RELAY_RESPONSE_V2,
};

use crate::error::BootstrapError;
use crate::wire::{
    MissionKind, canonical_ascii_json_bytes, canonical_utf8_json_bytes, decode_strict_bounded,
    deserialize_canonical_uuid, deserialize_non_blank_id, deserialize_positive_i64,
    deserialize_prefixed_sha256, encode_bounded_utf8_request_with_limit, is_python_whitespace,
    parse_canonical_uuid, parse_prefixed_sha256, prefixed_sha256,
};

/// Alias canonique de [`AifmLlmRelayRequest`] (`aifm.worker.llm-relay.request.v2`), source unique
/// de vérité partagée avec `unleash-model-router`.
pub type WorkerLlmRelayRequest = AifmLlmRelayRequest;

/// Alias canonique de [`AifmLlmRelayResponse`] (`aifm.worker.llm-relay.response.v2`), source unique
/// de vérité partagée avec `unleash-model-router`.
pub type WorkerLlmRelayResponse = AifmLlmRelayResponse;

/// Version de schéma de la requête `POST /internal/v1/worker-missions/artifacts`.
pub const SCHEMA_ARTIFACT_REQUEST_V2: &str = "aifm.worker.artifact.submit.v2";

/// Version de schéma du reçu durable retourné par `POST /internal/v1/worker-missions/artifacts`.
pub const SCHEMA_ARTIFACT_RECEIPT_V2: &str = "aifm.worker.artifact.v2";

/// Version de schéma de la requête `POST /internal/v1/worker-missions/events`.
pub const SCHEMA_EVENT_REQUEST_V2: &str = "aifm.worker.event.publish.v2";

/// Version de schéma du reçu retourné par `POST /internal/v1/worker-missions/events`.
pub const SCHEMA_EVENT_RECEIPT_V2: &str = "aifm.worker.event.v2";

/// Version de schéma de la requête `POST /internal/v1/worker-missions/checkpoint`.
pub const SCHEMA_CHECKPOINT_REQUEST_V2: &str = "aifm.worker.checkpoint.save.v2";

/// Version de schéma du reçu durable retourné par `POST /internal/v1/worker-missions/checkpoint`.
pub const SCHEMA_CHECKPOINT_RECEIPT_V2: &str = "aifm.worker.checkpoint.v2";

/// Version de schéma du blob canonique interne persisté dans un checkpoint suspendu.
pub const SCHEMA_CHECKPOINT_BLOB_V2: &str = "unleash.aifm-checkpoint-blob.v2";

/// Version de schéma de la requête `POST /internal/v1/worker-missions/resume-context`.
pub const SCHEMA_RESUME_CONTEXT_REQUEST_V2: &str = "aifm.worker.resume.request.v2";

/// Version de schéma de la réponse vérifiée retournée par `POST /internal/v1/worker-missions/resume-context`.
pub const SCHEMA_RESUME_CONTEXT_V2: &str = "aifm.worker.resume.v2";

/// Version de schéma de la requête `POST /internal/v1/worker-missions/tool-proxy/execute`.
pub const SCHEMA_TOOL_PROXY_EXECUTE_REQUEST_V2: &str = "aifm.worker.tool-proxy.execute.request.v2";

/// Version de schéma de la réponse `POST /internal/v1/worker-missions/tool-proxy/execute`.
pub const SCHEMA_TOOL_PROXY_EXECUTE_RESPONSE_V2: &str =
    "aifm.worker.tool-proxy.execute.response.v2";

/// État nominal d'un checkpoint suspendu en attente d'approbation humaine (`GuardPort v1.1`).
pub const CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL: &str = "WAITING_HUMAN_APPROVAL";

/// État d'un checkpoint suspendu sur pause transitoire réessayable (`PAUSED_RETRYABLE`).
pub const CHECKPOINT_STATE_PAUSED_RETRYABLE: &str = "PAUSED_RETRYABLE";

/// Code `400` retourné par C12 lorsqu'un secret ou jeton interdit est détecté dans le payload/en-têtes.
pub const ERR_SECRET_MATERIAL_FORBIDDEN: &str = "SECRET_MATERIAL_FORBIDDEN";

/// Code `403` retourné par C12 lorsque la mission ou son acteur a été révoqué.
pub const ERR_MISSION_REVOKED: &str = "MISSION_REVOKED";

/// Code `403` retourné par C12 lorsque l'approbation humaine est refusée, expirée ou révoquée.
pub const ERR_APPROVAL_DENIED_OR_REVOKED: &str = "APPROVAL_DENIED_OR_REVOKED";

/// Code `409` retourné par C12 lors d'une réutilisation d'`Idempotency-Key` avec un `X-Request-Digest` différent.
pub const ERR_IDEMPOTENCY_CONFLICT: &str = "idempotency_conflict";

/// Code `409` retourné par C12 lorsque Pod 1 n'est pas encore terminé lors de la reprise Pod 2.
pub const ERR_POD1_NOT_TERMINATED: &str = "POD1_NOT_TERMINATED";

/// Code `409` retourné par C12 lorsque le nonce à usage unique Tool Proxy a déjà été consommé.
pub const ERR_TOOL_PROXY_NONCE_ALREADY_CONSUMED: &str = "TOOL_PROXY_NONCE_ALREADY_CONSUMED";

/// Code `409` retourné par C12 lorsqu'une exécution Tool Proxy antérieure est en issue inconnue (`INV-035`).
pub const ERR_TOOL_PROXY_OUTCOME_UNKNOWN: &str = "TOOL_PROXY_OUTCOME_UNKNOWN";

/// Code `409` retourné par C12 contre un Pod zombie dépassé par une nouvelle tentative (`ADR 0012`).
pub const ERR_STALE_ATTEMPT_FENCED: &str = "STALE_ATTEMPT_FENCED";

/// Code `409` retourné par C12 en cas de divergence sur `report_sha256` (`/batch-report`).
pub const ERR_REPORT_DIGEST_CONFLICT: &str = "REPORT_DIGEST_CONFLICT";

/// Code `503` non réessayable retourné par C12/C14 lorsque le fournisseur local est indisponible sans repli externe.
pub const ERR_PROVIDER_UNAVAILABLE_NO_EXTERNAL_FALLBACK: &str =
    "provider_unavailable_no_external_fallback";

/// Plafond strict des octets bruts d'un artefact inline déposé vers `C07` (`4 MiB`).
pub const MAX_ARTIFACT_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;

/// Plafond encodé Base64 pour [`MAX_ARTIFACT_PAYLOAD_BYTES`] (`5 592 408` octets, `OpenAPI` v2).
pub const MAX_ARTIFACT_BASE64_BYTES: usize = 5_592_408;

/// Plafond strict en octets JSON pour la requête `POST /artifacts` (`6 MiB`, `OpenAPI` v2).
pub const MAX_ARTIFACT_REQUEST_BYTES: usize = 6 * 1024 * 1024;

/// Plafond strict en octets pour la réponse de `/artifacts` (`64 KiB`).
pub const MAX_ARTIFACT_RECEIPT_BYTES: usize = 65_536;

/// Plafond strict en octets JSON pour `POST /events` (`16 KiB`, `OpenAPI` v2).
pub const MAX_EVENT_REQUEST_BYTES: usize = 16 * 1024;

/// Nombre maximal de compteurs numériques autorisés sur `POST /events`.
pub const MAX_EVENT_COUNTERS: usize = 8;

/// Borne supérieure canonique de `sequence` pour `POST /internal/v1/worker-missions/events`
/// (`i32::MAX = 2_147_483_647`), alignée sur la colonne SQL `INTEGER` côté AIFM `C12` (`M298 C7`).
pub const MAX_EVENT_SEQUENCE: u64 = i32::MAX as u64;

/// Calcule strictement la séquence suivante (`previous + 1`) dans le domaine fermé
/// `1..=MAX_EVENT_SEQUENCE` (`1..=2_147_483_647`) aligné avec AIFM `C12`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si `previous >= MAX_EVENT_SEQUENCE`
/// (empêchant toute émission de `sequence > i32::MAX` ou de saturation silencieuse).
pub fn checked_next_event_sequence(previous: u64) -> Result<u64, BootstrapError> {
    if previous >= MAX_EVENT_SEQUENCE {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "sequence event hors domaine AIFM C12 : previous={previous} >= MAX_EVENT_SEQUENCE ({MAX_EVENT_SEQUENCE})"
            ),
        });
    }
    Ok(previous + 1)
}

/// Plafond strict en octets bruts pour le blob d'un checkpoint suspendu (`256 KiB`, `OpenAPI` v2).
pub const MAX_CHECKPOINT_BLOB_BYTES: usize = 256 * 1024;

/// Plafond encodé Base64 pour [`MAX_CHECKPOINT_BLOB_BYTES`] (`349 528` octets, `OpenAPI` v2).
pub const MAX_CHECKPOINT_BASE64_BYTES: usize = 349_528;

/// Plafond strict en octets JSON pour `POST /checkpoint` (`512 KiB`, `OpenAPI` v2).
pub const MAX_CHECKPOINT_REQUEST_BYTES: usize = 512 * 1024;

/// Plafond strict en octets JSON pour `POST /resume-context` requête (`16 KiB`, `OpenAPI` v2).
pub const MAX_RESUME_CONTEXT_REQUEST_BYTES: usize = 16 * 1024;

/// Plafond strict en octets pour la réponse `POST /resume-context` (`512 KiB`).
pub const MAX_RESUME_CONTEXT_BYTES: usize = 512 * 1024;

/// Plafond strict en octets pour les appels `POST /tool-proxy/execute` (`256 KiB`, `OpenAPI` v2).
pub const MAX_TOOL_PROXY_BYTES: usize = 256 * 1024;

/// Plafond strict en octets JSON canoniques pour `action_payload` (`64 KiB`, `OpenAPI` v2).
pub const MAX_ACTION_PAYLOAD_BYTES: usize = 64 * 1024;

/// Type fermé d'artefact déposé vers `POST /internal/v1/worker-missions/artifacts` (`C07`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    /// Rapport synthétique ou d'analyse.
    Report,
    /// Correctif / patch diff.
    Patch,
    /// Résumé borné de journaux d'exécution.
    LogSummary,
    /// Extrait de jeu de données structuré.
    DatasetExtract,
    /// Capture ou extraction Web sourcée.
    WebCapture,
}

impl ArtifactKind {
    /// Parse un libellé `snake_case` fermé.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] si la valeur est hors catalogue.
    pub fn parse_str(raw: &str) -> Result<Self, BootstrapError> {
        match raw {
            "report" => Ok(Self::Report),
            "patch" => Ok(Self::Patch),
            "log_summary" => Ok(Self::LogSummary),
            "dataset_extract" => Ok(Self::DatasetExtract),
            "web_capture" => Ok(Self::WebCapture),
            other => Err(BootstrapError::ConfigValidation {
                reason: format!(
                    "artifact_kind '{other}' invalide (attendu report|patch|log_summary|dataset_extract|web_capture)"
                ),
            }),
        }
    }
}

/// Statut fermé du scan antivirus / quarantaine `C07` retourné par `POST /artifacts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ArtifactScanStatus {
    /// Artefact sain vérifié.
    Clean,
    /// Signature malveillante détectée.
    Infected,
    /// Maintenu en quarantaine `C07`.
    Quarantined,
}

/// Provenance optionnelle et fermée d'un artefact (`POST /internal/v1/worker-missions/artifacts`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactProvenance {
    /// URL HTTPS sans query string, fragment ni caractères de contrôle (`<= 512`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// Horodatage RFC 3339 complet avec fuseau horaire ou `Z`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<String>,
    /// Empreinte `sha256:<64hex>` de la source originale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_digest: Option<String>,
}

impl ArtifactProvenance {
    /// Valide les bornes et formats `OpenAPI` v2 de la provenance.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si un champ viole le schéma fermé.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if let Some(ref url) = self.source_url {
            validate_provenance_source_url(url)?;
        }
        if let Some(ref fetched_at) = self.fetched_at {
            if !fetched_at.contains('T') && !fetched_at.contains('t') {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "provenance.fetched_at exige un horodatage RFC 3339 complet",
                    ),
                });
            }
            DateTime::parse_from_rfc3339(fetched_at).map_err(|_| {
                BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "provenance.fetched_at invalide (RFC 3339 avec fuseau horaire requis)",
                    ),
                }
            })?;
        }
        if let Some(ref digest) = self.source_digest {
            parse_prefixed_sha256(digest).map_err(|reason| BootstrapError::IntegrityViolation {
                reason: format!("provenance.source_digest invalide : {reason}"),
            })?;
        }
        Ok(())
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/artifacts` (`aifm.worker.artifact.submit.v2`).
///
/// Plafond inline strict : `4 MiB` bruts (`content_base64 <= 5 592 408` octets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerArtifactRequest {
    /// Identifiant de contrat (`aifm.worker.artifact.submit.v2`).
    pub schema_version: String,
    /// UUID canonique de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Identifiant de l'étape productrice (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    #[serde(deserialize_with = "deserialize_step_id")]
    pub step_id: String,
    /// Nature fermée de l'artefact (`report`, `patch`, `log_summary`, `dataset_extract`, `web_capture`).
    pub artifact_kind: ArtifactKind,
    /// Nom de fichier sûr (`^(?!.*\.\.)[A-Za-z0-9._ -]{1,128}$`).
    #[serde(deserialize_with = "deserialize_artifact_filename")]
    pub filename: String,
    /// Type MIME fermé (`text/plain`, `text/markdown`, `application/json`, `application/pdf`, `text/x-diff`).
    #[serde(deserialize_with = "deserialize_artifact_mime_type")]
    pub mime_type: String,
    /// Empreinte `sha256:<64hex>` des octets bruts décodés.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub sha256: String,
    /// Contenu brut encodé en Base64 standard (`1..=5 592 408`).
    pub content_base64: String,
    /// Provenance optionnelle auditée.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ArtifactProvenance>,
}

/// Alias `OpenAPI` canonique de [`WorkerArtifactRequest`].
pub type SubmitArtifactRequest = WorkerArtifactRequest;

impl WorkerArtifactRequest {
    /// Construit une requête `/artifacts` en calculant le SHA-256 exact sur `raw_bytes` (`<= 4 MiB`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si `raw_bytes` est vide ou dépasse `4 MiB`,
    /// ou si un champ viole les bornes fermées `OpenAPI` v2.
    #[expect(
        clippy::too_many_arguments,
        reason = "Contrat fermé SubmitArtifactRequest OpenAPI v2"
    )]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        step_id: String,
        artifact_kind: ArtifactKind,
        filename: String,
        mime_type: String,
        raw_bytes: &[u8],
        provenance: Option<ArtifactProvenance>,
    ) -> Result<Self, BootstrapError> {
        if raw_bytes.is_empty() || raw_bytes.len() > MAX_ARTIFACT_PAYLOAD_BYTES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "taille d'artefact hors bornes ({} octets, 1..={MAX_ARTIFACT_PAYLOAD_BYTES})",
                    raw_bytes.len()
                ),
            });
        }
        let sha256 = prefixed_sha256(raw_bytes);
        let content_base64 = BASE64_STANDARD.encode(raw_bytes);
        let req = Self {
            schema_version: String::from(SCHEMA_ARTIFACT_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            step_id,
            artifact_kind,
            filename,
            mime_type,
            sha256,
            content_base64,
            provenance,
        };
        let _ = req.validate_and_decode_bytes()?;
        Ok(req)
    }

    /// Décode `content_base64`, vérifie `sha256`, la provenance et les bornes `OpenAPI` v2.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas d'écart ou de dépassement de taille.
    pub fn validate_and_decode_bytes(&self) -> Result<Vec<u8>, BootstrapError> {
        if self.schema_version != SCHEMA_ARTIFACT_REQUEST_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version artefact inattendu '{}' (attendu '{SCHEMA_ARTIFACT_REQUEST_V2}')",
                    self.schema_version
                ),
            });
        }
        require_canonical_uuid(&self.mission_id, "mission_id")?;
        require_canonical_uuid(&self.attempt_id, "attempt_id")?;
        validate_step_identifier(&self.step_id, "step_id")?;
        validate_artifact_filename(&self.filename)?;
        validate_artifact_mime_type(&self.mime_type)?;
        if let Some(ref prov) = self.provenance {
            prov.validate()?;
        }
        if self.content_base64.is_empty() || self.content_base64.len() > MAX_ARTIFACT_BASE64_BYTES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "content_base64 artefact hors bornes ({} octets, max {MAX_ARTIFACT_BASE64_BYTES})",
                    self.content_base64.len()
                ),
            });
        }
        let raw = BASE64_STANDARD
            .decode(self.content_base64.as_bytes())
            .map_err(|err| BootstrapError::IntegrityViolation {
                reason: format!("décodage base64 artefact échoué : {err}"),
            })?;
        if raw.is_empty() || raw.len() > MAX_ARTIFACT_PAYLOAD_BYTES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "octets décodés artefact hors bornes ({} octets, 1..={MAX_ARTIFACT_PAYLOAD_BYTES})",
                    raw.len()
                ),
            });
        }
        let computed = prefixed_sha256(&raw);
        if computed != self.sha256 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "sha256 artefact divergent : calculé {computed}, déclaré {}",
                    self.sha256
                ),
            });
        }
        let _ = encode_bounded_utf8_request_with_limit(self, MAX_ARTIFACT_REQUEST_BYTES)?;
        Ok(raw)
    }
}

/// Reçu durable retourné par `POST /internal/v1/worker-missions/artifacts` (`201` ou `200` idempotent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerArtifactReceipt {
    /// Identifiant de contrat (`aifm.worker.artifact.v2`).
    pub schema_version: String,
    /// UUID de corrélation retourné par C12.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub correlation_id: String,
    /// UUID de l'artefact enregistré.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub artifact_id: String,
    /// UUID documentaire `C07` attribué.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub doc_id: String,
    /// Empreinte SHA-256 enregistrée côté `C07`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub sha256: String,
    /// Longueur vérifiée en octets bruts (`>= 1`).
    #[serde(deserialize_with = "deserialize_artifact_byte_len")]
    pub byte_length: u64,
    /// Résultat du scan antivirus (`CLEAN`, `INFECTED`, `QUARANTINED`).
    pub scan_status: ArtifactScanStatus,
    /// Indique si l'artefact est placé en quarantaine `C07`.
    pub quarantined: bool,
}

/// Alias `OpenAPI` canonique de [`WorkerArtifactReceipt`].
pub type SubmitArtifactResponse = WorkerArtifactReceipt;

/// Type fermé d'événement jalon publié vers `POST /internal/v1/worker-missions/events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WorkerEventKind {
    /// Étape démarrée.
    StepStarted,
    /// Progression intermédiaire d'étape.
    StepProgress,
    /// Étape terminée.
    StepCompleted,
    /// Checkpoint sauvegardé sur C12.
    CheckpointSaved,
    /// Approbation humaine requise (`approval_request_id` obligatoire).
    ApprovalRequired,
    /// Reprise engagée sur Pod 2.
    Resumed,
    /// Artefact déposé dans `C07`.
    ArtifactStored,
    /// Exécution terminée avec succès.
    RunCompleted,
    /// Exécution terminée en échec.
    RunFailed,
    /// Exécution interrompue sur révocation.
    RunRevoked,
}

/// Requête fermée pour `POST /internal/v1/worker-missions/events` (`aifm.worker.event.publish.v2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerEventRequest {
    /// Identifiant de contrat (`aifm.worker.event.publish.v2`).
    pub schema_version: String,
    /// UUID canonique de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Numéro de séquence monotone (`1..=MAX_EVENT_SEQUENCE`, soit `1..=i32::MAX`).
    #[serde(deserialize_with = "deserialize_event_sequence")]
    pub sequence: u64,
    /// Type d'événement fermé (`STEP_STARTED`, `STEP_PROGRESS`, etc.).
    pub event_kind: WorkerEventKind,
    /// Identifiant de l'étape courante (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    #[serde(deserialize_with = "deserialize_step_id")]
    pub step_id: String,
    /// Statut borné (`^[A-Za-z0-9._-]{1,64}$`).
    #[serde(deserialize_with = "deserialize_event_status")]
    pub status: String,
    /// Pourcentage d'avancement (`0..=100`).
    #[serde(deserialize_with = "deserialize_progress_percent")]
    pub progress_percent: u8,
    /// Identifiant `approval_request_id` corrélé (`appr_v1_<32hex>` ou UUID non-nil), obligatoire si `APPROVAL_REQUIRED`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_request_id: Option<String>,
    /// Compteurs numériques bornés (`<= 8` clés `^[a-z][a-z0-9_]{0,31}$`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counters: Option<BTreeMap<String, u64>>,
}

/// Alias `OpenAPI` canonique de [`WorkerEventRequest`].
pub type PublishWorkerEventRequest = WorkerEventRequest;

impl WorkerEventRequest {
    /// Construit et valide un événement jalon fermé pour `POST /internal/v1/worker-missions/events`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si un champ viole les bornes ou la limite `16 KiB`.
    #[expect(
        clippy::too_many_arguments,
        reason = "Contrat fermé PublishWorkerEventRequest OpenAPI v2"
    )]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        sequence: u64,
        event_kind: WorkerEventKind,
        step_id: String,
        status: String,
        progress_percent: u8,
        approval_request_id: Option<String>,
        counters: Option<BTreeMap<String, u64>>,
    ) -> Result<Self, BootstrapError> {
        let req = Self {
            schema_version: String::from(SCHEMA_EVENT_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            sequence,
            event_kind,
            step_id,
            status,
            progress_percent,
            approval_request_id,
            counters,
        };
        req.validate()?;
        Ok(req)
    }

    /// Valide les bornes, la présence obligatoire de `approval_request_id` sur `APPROVAL_REQUIRED`,
    /// les compteurs et la limite `<= 16 KiB`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas de violation de contrat.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_EVENT_REQUEST_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version event inattendu '{}' (attendu '{SCHEMA_EVENT_REQUEST_V2}')",
                    self.schema_version
                ),
            });
        }
        require_canonical_uuid(&self.mission_id, "mission_id")?;
        require_canonical_uuid(&self.attempt_id, "attempt_id")?;
        if self.sequence == 0 || self.sequence > MAX_EVENT_SEQUENCE {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "sequence event ({}) doit être compris entre 1 et MAX_EVENT_SEQUENCE ({MAX_EVENT_SEQUENCE}, i32::MAX)",
                    self.sequence
                ),
            });
        }
        validate_step_identifier(&self.step_id, "step_id")?;
        validate_event_status(&self.status)?;
        if self.progress_percent > 100 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "progress_percent hors bornes ({} > 100)",
                    self.progress_percent
                ),
            });
        }
        match &self.approval_request_id {
            Some(req_id) => validate_approval_request_id(req_id, "approval_request_id")?,
            None if self.event_kind == WorkerEventKind::ApprovalRequired => {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from("event_kind=APPROVAL_REQUIRED exige approval_request_id"),
                });
            }
            None => {}
        }
        if let Some(ref counters) = self.counters {
            if counters.len() > MAX_EVENT_COUNTERS {
                return Err(BootstrapError::IntegrityViolation {
                    reason: format!(
                        "counters dépasse le maximum de {MAX_EVENT_COUNTERS} entrées ({})",
                        counters.len()
                    ),
                });
            }
            for key in counters.keys() {
                validate_counter_key(key)?;
            }
        }
        let _ = encode_bounded_utf8_request_with_limit(self, MAX_EVENT_REQUEST_BYTES)?;
        Ok(())
    }

    /// Calcule l'empreinte canonique `sha256:<64hex>` (`RFC 8785` UTF-8) couvrant l'intégralité
    /// du contrat de l'événement, y compris la carte `counters` (`M298 C7`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si la requête viole le contrat fermé.
    pub fn canonical_digest_sha256(&self) -> Result<String, BootstrapError> {
        self.validate()?;
        let canonical = encode_bounded_utf8_request_with_limit(self, MAX_EVENT_REQUEST_BYTES)?;
        Ok(prefixed_sha256(&canonical))
    }

    /// Vérifie l'identité sémantique complète de deux requêtes `/events` en vue d'un rejeu
    /// idempotent (`M298 C7`) : toute divergence sur les champs ou sur `counters` retourne `false`.
    #[must_use]
    pub fn same_semantic_event(&self, other: &Self) -> bool {
        self.schema_version == other.schema_version
            && self.mission_id == other.mission_id
            && self.attempt_id == other.attempt_id
            && self.sequence == other.sequence
            && self.event_kind == other.event_kind
            && self.step_id == other.step_id
            && self.status == other.status
            && self.progress_percent == other.progress_percent
            && self.approval_request_id == other.approval_request_id
            && self.counters == other.counters
    }
}

/// Reçu retourné par `POST /internal/v1/worker-missions/events` (`aifm.worker.event.v2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerEventReceipt {
    /// Identifiant de contrat (`aifm.worker.event.v2`).
    pub schema_version: String,
    /// UUID de corrélation retourné par C12.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub correlation_id: String,
    /// UUID attribué à l'événement enregistré.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub event_id: String,
    /// Numéro de séquence confirmé (`1..=MAX_EVENT_SEQUENCE`, soit `1..=i32::MAX`).
    #[serde(deserialize_with = "deserialize_event_sequence")]
    pub sequence: u64,
    /// Toujours `true`.
    pub accepted: bool,
}

/// Alias `OpenAPI` canonique de [`WorkerEventReceipt`].
pub type PublishWorkerEventResponse = WorkerEventReceipt;

/// État fermé d'un checkpoint sauvegardé sur `POST /internal/v1/worker-missions/checkpoint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CheckpointState {
    /// Suspension en attente de décision humaine (`GuardPort v1.1 / C15`), libération Pod 1.
    WaitingHumanApproval,
    /// Pause transitoire réessayable (sans aucun champ d'approbation).
    PausedRetryable,
}

impl CheckpointState {
    /// Représentation canonique `OpenAPI`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WaitingHumanApproval => CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL,
            Self::PausedRetryable => CHECKPOINT_STATE_PAUSED_RETRYABLE,
        }
    }
}

/// Contenu structuré sérialisé dans `checkpoint_payload_b64` avant arrêt du Pod 1 sur `require_approval`.
///
/// Conserve explicitement les **trois identifiants distincts corrélés** (`approval_request_id`
/// `appr_v1_<32hex>`, `action_id` UUID C15, `previous_evaluation_id` Phase 1 `ai-guard`) sans
/// jamais présumer leur égalité.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuspendedCheckpointBlob {
    /// Version du format interne du blob (`unleash.aifm-checkpoint-blob.v2`).
    #[serde(default = "default_checkpoint_blob_schema")]
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID optionnel de la tentative Pod 1 ayant suspendu le run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    /// Type de mission suspendue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_kind: Option<MissionKind>,
    /// UUID optionnel du run local/AIFM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Identifiant d'étape suspendue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    /// Identifiant `approval_request_id` issu d'`ai-guard` Phase 1 (`appr_v1_<32hex>` ou UUID non-nil).
    pub approval_request_id: String,
    /// UUID de l'action C15 soumise à `ai-guard` Phase 1.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub action_id: String,
    /// Identifiant `evaluation_id` retourné par `ai-guard` Phase 1 (strictement distinct de `action_id` et `approval_request_id`).
    pub previous_evaluation_id: String,
    /// Digest canonique `sha256:<64hex>` de l'intention d'action.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub action_canonical_digest: String,
    /// Digest d'approbation canonique optionnel renvoyé par `ai-guard` Phase 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_approval_digest: Option<String>,
    /// Horodatage Unix d'expiration en secondes émis par `ai-guard` Phase 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_expires_at: Option<i64>,
    /// Identifiant fermé du connecteur C15 cible (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<String>,
    /// Verbe d'action expurgé (ex. `erp.order_calibration`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_verb: Option<String>,
    /// Périmètre cible normalisé sans secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_scope: Option<String>,
    /// Paramètres d'action expurgés destinés au Tool Proxy `C15` (zéro token OAuth).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_payload: Option<Value>,
    /// Curseur d'état local optionnel pour la reprise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_state_cursor: Option<Value>,
    /// Dernière séquence d'événement `/events` réservée par Pod 1 (permet à Pod 2 de poursuivre
    /// strictement monotone sur la partition `worker-events:{mission_id}` côté AIFM C12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_sequence: Option<u64>,
    /// Identifiant UUID optionnel du tenant propriétaire scellé au checkpoint (`ovpt.workspaces.v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    /// Identifiant UUID optionnel du workspace métier/données scellé au checkpoint (zéro reprise croisée).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_id: Option<String>,
}

fn default_checkpoint_blob_schema() -> String {
    String::from(SCHEMA_CHECKPOINT_BLOB_V2)
}

impl SuspendedCheckpointBlob {
    /// Sérialise ce blob en JSON canonique (`<= 256 KiB`) et retourne `(payload_b64, checkpoint_digest)`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si la taille dépasse `256 KiB`.
    pub fn to_canonical_b64_with_digest(&self) -> Result<(String, String), BootstrapError> {
        let value =
            serde_json::to_value(self).map_err(|err| BootstrapError::IntegrityViolation {
                reason: format!("sérialisation checkpoint_blob impossible : {err}"),
            })?;
        let bytes = canonical_ascii_json_bytes(&value)?;
        if bytes.is_empty() || bytes.len() > MAX_CHECKPOINT_BLOB_BYTES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "taille checkpoint_blob hors bornes ({} octets, max {MAX_CHECKPOINT_BLOB_BYTES})",
                    bytes.len()
                ),
            });
        }
        let digest = prefixed_sha256(&bytes);
        let b64 = BASE64_STANDARD.encode(&bytes);
        if b64.len() > MAX_CHECKPOINT_BASE64_BYTES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "checkpoint_payload_b64 dépasse {MAX_CHECKPOINT_BASE64_BYTES} octets"
                ),
            });
        }
        Ok((b64, digest))
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/checkpoint` (`aifm.worker.checkpoint.save.v2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerCheckpointRequest {
    /// Identifiant de contrat (`aifm.worker.checkpoint.save.v2`).
    pub schema_version: String,
    /// UUID canonique de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique de la tentative Pod 1.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Identifiant de l'étape suspendue (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    #[serde(deserialize_with = "deserialize_step_id")]
    pub step_id: String,
    /// État fermé (`WAITING_HUMAN_APPROVAL` ou `PAUSED_RETRYABLE`).
    pub checkpoint_state: CheckpointState,
    /// Empreinte `sha256:<64hex>` sur les octets bruts décodés de `checkpoint_payload_b64`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub checkpoint_digest: String,
    /// Octets du checkpoint encodés en Base64 standard (`1..=349 528`, décodés `<= 256 KiB`).
    pub checkpoint_payload_b64: String,
    /// Identifiant `approval_request_id` (`appr_v1_<32hex>` ou UUID non-nil == `action_id`) — uniquement si `WAITING_HUMAN_APPROVAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_request_id: Option<String>,
    /// UUID de l'action C15 — uniquement si `WAITING_HUMAN_APPROVAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    /// Identifiant `evaluation_id` Phase 1 `ai-guard` (distinct de `action_id` et `approval_request_id`) — uniquement si `WAITING_HUMAN_APPROVAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_evaluation_id: Option<String>,
    /// Digest canonique `sha256:<64hex>` de l'action — uniquement si `WAITING_HUMAN_APPROVAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_canonical_digest: Option<String>,
    /// Digest d'approbation canonique renvoyé par `ai-guard` Phase 1 — optionnel si `WAITING_HUMAN_APPROVAL`, interdit si `PAUSED_RETRYABLE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_approval_digest: Option<String>,
    /// Horodatage Unix d'expiration (secondes, `>= 1`) émis par `ai-guard` Phase 1 — optionnel si `WAITING_HUMAN_APPROVAL`, interdit si `PAUSED_RETRYABLE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_expires_at: Option<i64>,
    /// Identifiant UUID optionnel du workspace métier/données (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_id: Option<String>,
    /// OPUS-070 : connecteur `C15` scellé dans le blob, que C12 lie à l'approbation (`WAITING_HUMAN_APPROVAL`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<String>,
    /// OPUS-070 : verbe d'action montré à l'approbateur (`^[A-Za-z0-9._:-]{1,128}$`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// OPUS-070 : périmètre cible expurgé montré à l'approbateur (`<= 512` caractères, zéro secret).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_summary: Option<String>,
}

/// Alias `OpenAPI` canonique de [`WorkerCheckpointRequest`].
pub type SaveCheckpointRequest = WorkerCheckpointRequest;

impl WorkerCheckpointRequest {
    /// Construit et vérifie une requête `/checkpoint` en état `WAITING_HUMAN_APPROVAL`
    /// avec les 6 champs d'approbation fermés `GuardPort v1.1`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si un identifiant, un digest ou la taille échoue.
    #[expect(
        clippy::too_many_arguments,
        reason = "Contrat fermé SaveCheckpointRequest WAITING_HUMAN_APPROVAL (6 champs approbation OpenAPI v2)"
    )]
    pub fn new_waiting_approval(
        mission_id: Uuid,
        attempt_id: Uuid,
        step_id: String,
        checkpoint_payload_b64: String,
        checkpoint_digest: String,
        approval_request_id: String,
        action_id: Uuid,
        previous_evaluation_id: String,
        action_canonical_digest: String,
        guard_approval_digest: Option<String>,
        approval_expires_at: Option<i64>,
    ) -> Result<Self, BootstrapError> {
        let req = Self {
            schema_version: String::from(SCHEMA_CHECKPOINT_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            step_id,
            checkpoint_state: CheckpointState::WaitingHumanApproval,
            checkpoint_digest,
            checkpoint_payload_b64,
            approval_request_id: Some(approval_request_id),
            action_id: Some(action_id.hyphenated().to_string()),
            previous_evaluation_id: Some(previous_evaluation_id),
            action_canonical_digest: Some(action_canonical_digest),
            guard_approval_digest,
            approval_expires_at,
            data_workspace_id: None,
            connector_id: None,
            tool_name: None,
            action_summary: None,
        };
        req.validate()?;
        Ok(req)
    }

    /// Attache explicitement l'identifiant canonique `data_workspace_id` non-nil à la requête `/checkpoint`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si l'UUID est nul.
    pub fn with_data_workspace_id(mut self, workspace_id: Uuid) -> Result<Self, BootstrapError> {
        if workspace_id.is_nil() {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from("data_workspace_id nul interdit sur /checkpoint"),
            });
        }
        self.data_workspace_id = Some(workspace_id.hyphenated().to_string());
        self.validate()?;
        Ok(self)
    }

    /// OPUS-070 : recopie et valide depuis le blob scellé le connecteur, le verbe et le périmètre
    /// montrés à l'approbateur `C15` (`WAITING_HUMAN_APPROVAL`).
    ///
    /// Toute forme incomplète (champ absent, vide, blanc, hors grammaire ou porteur de secret) est
    /// refusée en fail-closed avant émission vers `C12`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si l'un des trois champs manque, sort de la
    /// grammaire `C12` ou contient un marqueur de secret.
    pub fn with_c15_action_display(
        mut self,
        blob: &SuspendedCheckpointBlob,
    ) -> Result<Self, BootstrapError> {
        let connector_id =
            blob.connector_id
                .as_deref()
                .ok_or_else(|| BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "WAITING_HUMAN_APPROVAL exige connector_id scellé dans le blob checkpoint",
                    ),
                })?;
        let tool_name =
            blob.action_verb
                .as_deref()
                .ok_or_else(|| BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "WAITING_HUMAN_APPROVAL exige tool_name (action_verb) scellé dans le blob checkpoint",
                    ),
                })?;
        let raw_summary =
            blob.target_scope
                .as_deref()
                .ok_or_else(|| BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "WAITING_HUMAN_APPROVAL exige action_summary (target_scope) scellé dans le blob checkpoint",
                    ),
                })?;
        validate_scrubbed_event_text("action_summary", raw_summary, 512)?;
        self.connector_id = Some(connector_id.to_owned());
        self.tool_name = Some(tool_name.to_owned());
        self.action_summary = Some(raw_summary.trim().to_owned());
        self.validate()?;
        Ok(self)
    }

    /// Construit et vérifie une requête `/checkpoint` en état `PAUSED_RETRYABLE`
    /// en omettant strictement les 9 champs d'approbation et d'affichage `C15`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si le payload ou le digest est invalide.
    pub fn new_paused_retryable(
        mission_id: Uuid,
        attempt_id: Uuid,
        step_id: String,
        checkpoint_payload_b64: String,
        checkpoint_digest: String,
    ) -> Result<Self, BootstrapError> {
        let req = Self {
            schema_version: String::from(SCHEMA_CHECKPOINT_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            step_id,
            checkpoint_state: CheckpointState::PausedRetryable,
            checkpoint_digest,
            checkpoint_payload_b64,
            approval_request_id: None,
            action_id: None,
            previous_evaluation_id: None,
            action_canonical_digest: None,
            guard_approval_digest: None,
            approval_expires_at: None,
            data_workspace_id: None,
            connector_id: None,
            tool_name: None,
            action_summary: None,
        };
        req.validate()?;
        Ok(req)
    }

    /// Vérifie le format, le décodage Base64, le SHA-256 exact et les règles conditionnelles `OpenAPI` v2.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas de violation de contrat.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_CHECKPOINT_REQUEST_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version checkpoint inattendu '{}' (attendu '{SCHEMA_CHECKPOINT_REQUEST_V2}')",
                    self.schema_version
                ),
            });
        }
        require_canonical_uuid(&self.mission_id, "mission_id")?;
        require_canonical_uuid(&self.attempt_id, "attempt_id")?;
        if let Some(ref ws_id) = self.data_workspace_id {
            let _ = require_non_nil_canonical_uuid(ws_id, "data_workspace_id")?;
        }
        validate_step_identifier(&self.step_id, "step_id")?;
        let raw = decode_checkpoint_b64_and_verify(
            &self.checkpoint_payload_b64,
            &self.checkpoint_digest,
        )?;
        let _ = raw;

        match self.checkpoint_state {
            CheckpointState::WaitingHumanApproval => {
                let Some(ref approval_req_id) = self.approval_request_id else {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from("WAITING_HUMAN_APPROVAL exige approval_request_id"),
                    });
                };
                let Some(ref action_id) = self.action_id else {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from("WAITING_HUMAN_APPROVAL exige action_id"),
                    });
                };
                let Some(ref prev_eval_id) = self.previous_evaluation_id else {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from("WAITING_HUMAN_APPROVAL exige previous_evaluation_id"),
                    });
                };
                let Some(ref action_digest) = self.action_canonical_digest else {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "WAITING_HUMAN_APPROVAL exige action_canonical_digest",
                        ),
                    });
                };
                validate_approval_request_id(approval_req_id, "approval_request_id")?;
                require_canonical_uuid(action_id, "action_id")?;
                if is_canonical_lowercase_uuid(approval_req_id) && approval_req_id != action_id {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "approval_request_id au format UUID doit égaler action_id",
                        ),
                    });
                }
                validate_evaluation_id(prev_eval_id, "previous_evaluation_id")?;
                if prev_eval_id == action_id || prev_eval_id == approval_req_id {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "previous_evaluation_id doit être strictement distinct de action_id et approval_request_id",
                        ),
                    });
                }
                parse_prefixed_sha256(action_digest).map_err(|reason| {
                    BootstrapError::IntegrityViolation {
                        reason: format!("action_canonical_digest invalide : {reason}"),
                    }
                })?;
                if let Some(ref guard_digest) = self.guard_approval_digest {
                    parse_prefixed_sha256(guard_digest).map_err(|reason| {
                        BootstrapError::IntegrityViolation {
                            reason: format!("guard_approval_digest invalide : {reason}"),
                        }
                    })?;
                }
                if let Some(exp) = self.approval_expires_at
                    && exp < 1
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from("approval_expires_at doit être >= 1"),
                    });
                }
            }
            CheckpointState::PausedRetryable => {
                if self.approval_request_id.is_some()
                    || self.action_id.is_some()
                    || self.previous_evaluation_id.is_some()
                    || self.action_canonical_digest.is_some()
                    || self.guard_approval_digest.is_some()
                    || self.approval_expires_at.is_some()
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "PAUSED_RETRYABLE interdit les 6 champs d'approbation",
                        ),
                    });
                }
            }
        }
        self.validate_c15_action_display()?;
        let _ = encode_bounded_utf8_request_with_limit(self, MAX_CHECKPOINT_REQUEST_BYTES)?;
        Ok(())
    }

    /// OPUS-070 : champs `C15` d'affichage, admis seulement en `WAITING_HUMAN_APPROVAL` et bornés comme `C12`.
    fn validate_c15_action_display(&self) -> Result<(), BootstrapError> {
        let present = [&self.connector_id, &self.tool_name, &self.action_summary];
        if self.checkpoint_state == CheckpointState::PausedRetryable
            && present.iter().any(|f| f.is_some())
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from(
                    "PAUSED_RETRYABLE interdit connector_id, tool_name et action_summary",
                ),
            });
        }
        if let Some(ref cid) = self.connector_id {
            validate_connector_id(cid, "connector_id")?;
        }
        if let Some(ref verb) = self.tool_name {
            validate_evaluation_id(verb, "tool_name")?;
        }
        if let Some(ref scope) = self.action_summary {
            validate_scrubbed_event_text("action_summary", scope, 512)?;
        }
        Ok(())
    }
}

/// Reçu durable retourné par `POST /internal/v1/worker-missions/checkpoint` (`aifm.worker.checkpoint.v2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerCheckpointReceipt {
    /// Identifiant de contrat (`aifm.worker.checkpoint.v2`).
    pub schema_version: String,
    /// UUID de corrélation retourné par C12.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub correlation_id: String,
    /// UUID du checkpoint persisté.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub checkpoint_id: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Empreinte SHA-256 confirmée du checkpoint.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub checkpoint_digest: String,
    /// Indique que la libération immédiate du Pod 1 a été ordonnée via `AI-Guard`.
    pub pod_release_requested: bool,
}

/// Alias `OpenAPI` canonique de [`WorkerCheckpointReceipt`].
pub type SaveCheckpointResponse = WorkerCheckpointReceipt;

/// Structure `ApprovalResolutionV1_1` retournée par `POST /resume-context` et acceptée verbatim par
/// `ai-guard` Phase 2 `POST /v1/evaluate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalResolutionV1_1 {
    /// UUID unique de la décision d'approbation `C15`.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub approval_id: String,
    /// Identifiant d'évaluation Phase 1 retourné par `ai-guard` (distinct de `action_id` et `approval_request_id`).
    #[serde(deserialize_with = "deserialize_evaluation_id")]
    pub previous_evaluation_id: String,
    /// Décision fermée (toujours `"approved"` sur un `200` `/resume-context`).
    pub decision: String,
    /// Acteur humain ayant approuvé (`1..=256`, non blanc).
    #[serde(deserialize_with = "deserialize_non_blank_id")]
    pub actor_id: String,
    /// Horodatage UTC de décision en millisecondes (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub decided_at_ms: i64,
    /// Empreinte `sha256:<64hex>` d'approbation corrélée verbatim `GuardPort v1.1`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub approval_digest: String,
}

impl ApprovalResolutionV1_1 {
    /// Valide la conformité stricte avec `ApprovalResolutionV1_1` d'`ai-guard` / `OpenAPI` v2.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si `decision != "approved"` ou si un champ viole le schéma.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.decision != "approved" {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "approval_resolution.decision inattendu '{}' (attendu 'approved')",
                    self.decision
                ),
            });
        }
        validate_evaluation_id(
            &self.previous_evaluation_id,
            "approval_resolution.previous_evaluation_id",
        )?;
        require_canonical_uuid(&self.approval_id, "approval_resolution.approval_id")?;
        parse_prefixed_sha256(&self.approval_digest).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("approval_resolution.approval_digest invalide : {reason}"),
            }
        })?;
        if self.decided_at_ms < 1 {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from("approval_resolution.decided_at_ms doit être >= 1"),
            });
        }
        Ok(())
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/resume-context` (`aifm.worker.resume.request.v2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerResumeContextRequest {
    /// Identifiant de contrat (`aifm.worker.resume.request.v2`).
    pub schema_version: String,
    /// UUID canonique de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique de la tentative Pod 2.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Identifiant `pod_uid` du Pod 2 (`^[A-Za-z0-9._:-]{8,128}$`).
    #[serde(deserialize_with = "deserialize_pod_uid")]
    pub pod_uid: String,
    /// Empreinte `sha256:<64hex>` du checkpoint attendu.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub checkpoint_digest: String,
}

/// Alias `OpenAPI` canonique de [`WorkerResumeContextRequest`].
pub type ResumeContextRequest = WorkerResumeContextRequest;

impl WorkerResumeContextRequest {
    /// Construit et valide une requête `/resume-context` fermée pour Pod 2.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si `pod_uid` ou `checkpoint_digest` est invalide.
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        pod_uid: String,
        checkpoint_digest: String,
    ) -> Result<Self, BootstrapError> {
        validate_pod_uid(&pod_uid, "pod_uid")?;
        parse_prefixed_sha256(&checkpoint_digest).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("checkpoint_digest invalide : {reason}"),
            }
        })?;
        Ok(Self {
            schema_version: String::from(SCHEMA_RESUME_CONTEXT_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            pod_uid,
            checkpoint_digest,
        })
    }

    /// Valide les bornes `OpenAPI` v2 de la requête `/resume-context`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas de violation.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_RESUME_CONTEXT_REQUEST_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version resume-context requête inattendu '{}'",
                    self.schema_version
                ),
            });
        }
        require_canonical_uuid(&self.mission_id, "mission_id")?;
        require_canonical_uuid(&self.attempt_id, "attempt_id")?;
        validate_pod_uid(&self.pod_uid, "pod_uid")?;
        parse_prefixed_sha256(&self.checkpoint_digest).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("checkpoint_digest invalide : {reason}"),
            }
        })?;
        Ok(())
    }
}

/// Réponse vérifiée retournée par `POST /internal/v1/worker-missions/resume-context` (`aifm.worker.resume.v2`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerResumeContext {
    /// Identifiant de contrat (`aifm.worker.resume.v2`).
    pub schema_version: String,
    /// UUID de corrélation retourné par C12.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub correlation_id: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative Pod 2.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// État du checkpoint restauré (`WAITING_HUMAN_APPROVAL` ou `PAUSED_RETRYABLE`).
    pub checkpoint_state: CheckpointState,
    /// Empreinte `sha256:<64hex>` du checkpoint.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub checkpoint_digest: String,
    /// Octets du checkpoint encodés en Base64 standard (`<= 349 528`).
    pub checkpoint_payload_b64: String,
    /// Identifiant `approval_request_id` (`appr_v1_<32hex>` ou UUID non-nil) — uniquement si `WAITING_HUMAN_APPROVAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_request_id: Option<String>,
    /// UUID de l'action C15 — uniquement si `WAITING_HUMAN_APPROVAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    /// Digest canonique `sha256:<64hex>` de l'action — uniquement si `WAITING_HUMAN_APPROVAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_canonical_digest: Option<String>,
    /// Empreinte `sha256:<64hex>` signée du reçu d'approbation `C15` — uniquement si `WAITING_HUMAN_APPROVAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_receipt_digest: Option<String>,
    /// Structure `ApprovalResolutionV1_1` verbatim pour Phase 2 `ai-guard` — uniquement si `WAITING_HUMAN_APPROVAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_resolution: Option<ApprovalResolutionV1_1>,
    /// Nonce UUID à usage unique pour `POST /tool-proxy/execute` — uniquement si `WAITING_HUMAN_APPROVAL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_proxy_execution_nonce: Option<String>,
}

/// Alias `OpenAPI` canonique de [`WorkerResumeContext`].
pub type ResumeContextResponse = WorkerResumeContext;

impl WorkerResumeContext {
    /// Vérifie l'intégrité cryptographique complète de l'enveloppe `/resume-context` (schéma,
    /// Base64 + `checkpoint_digest`, et règles conditionnelles `WAITING_HUMAN_APPROVAL` /
    /// `PAUSED_RETRYABLE`) et retourne les octets bruts du checkpoint.
    ///
    /// Ne présume jamais `previous_evaluation_id == approval_request_id` ni
    /// `action_id == approval_request_id`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si une invariant cryptographique ou schéma échoue.
    pub fn validate_envelope(&self) -> Result<Vec<u8>, BootstrapError> {
        if self.schema_version != SCHEMA_RESUME_CONTEXT_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version resume-context inattendu '{}' (attendu '{SCHEMA_RESUME_CONTEXT_V2}')",
                    self.schema_version
                ),
            });
        }
        let _ = require_non_nil_canonical_uuid(&self.correlation_id, "correlation_id")?;
        let raw = decode_checkpoint_b64_and_verify(
            &self.checkpoint_payload_b64,
            &self.checkpoint_digest,
        )?;

        match self.checkpoint_state {
            CheckpointState::WaitingHumanApproval => {
                let Some(ref approval_req_id) = self.approval_request_id else {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "resume-context WAITING_HUMAN_APPROVAL sans approval_request_id",
                        ),
                    });
                };
                let Some(ref action_id) = self.action_id else {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "resume-context WAITING_HUMAN_APPROVAL sans action_id",
                        ),
                    });
                };
                let Some(ref action_digest) = self.action_canonical_digest else {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "resume-context WAITING_HUMAN_APPROVAL sans action_canonical_digest",
                        ),
                    });
                };
                let Some(ref receipt_digest) = self.approval_receipt_digest else {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "resume-context WAITING_HUMAN_APPROVAL sans approval_receipt_digest",
                        ),
                    });
                };
                let Some(ref resolution) = self.approval_resolution else {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "resume-context WAITING_HUMAN_APPROVAL sans approval_resolution",
                        ),
                    });
                };
                let Some(ref nonce) = self.tool_proxy_execution_nonce else {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "resume-context WAITING_HUMAN_APPROVAL sans tool_proxy_execution_nonce",
                        ),
                    });
                };
                validate_approval_request_id(approval_req_id, "approval_request_id")?;
                require_canonical_uuid(action_id, "action_id")?;
                parse_prefixed_sha256(action_digest).map_err(|reason| {
                    BootstrapError::IntegrityViolation {
                        reason: format!("action_canonical_digest invalide : {reason}"),
                    }
                })?;
                parse_prefixed_sha256(receipt_digest).map_err(|reason| {
                    BootstrapError::IntegrityViolation {
                        reason: format!("approval_receipt_digest invalide : {reason}"),
                    }
                })?;
                resolution.validate()?;
                if resolution.previous_evaluation_id == *action_id
                    || resolution.previous_evaluation_id == *approval_req_id
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "approval_resolution.previous_evaluation_id doit être distinct de action_id et approval_request_id",
                        ),
                    });
                }
                require_canonical_uuid(nonce, "tool_proxy_execution_nonce")?;
            }
            CheckpointState::PausedRetryable => {
                if self.approval_request_id.is_some()
                    || self.action_id.is_some()
                    || self.action_canonical_digest.is_some()
                    || self.approval_receipt_digest.is_some()
                    || self.approval_resolution.is_some()
                    || self.tool_proxy_execution_nonce.is_some()
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "resume-context PAUSED_RETRYABLE interdit les champs d'approbation",
                        ),
                    });
                }
            }
        }
        Ok(raw)
    }

    /// Décode le payload du checkpoint comme [`SuspendedCheckpointBlob`] et contrôle la concordance
    /// des trois identifiants distincts (`approval_request_id`, `action_id`, `previous_evaluation_id`)
    /// et du digest canonique `action_canonical_digest`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si le blob ou un identifiant diverge.
    pub fn validate_suspended_blob(&self) -> Result<SuspendedCheckpointBlob, BootstrapError> {
        let raw = self.validate_envelope()?;
        let text = std::str::from_utf8(&raw).map_err(|err| BootstrapError::IntegrityViolation {
            reason: format!("checkpoint_payload_b64 non UTF-8 : {err}"),
        })?;
        let blob: SuspendedCheckpointBlob =
            from_json_str_strict(text).map_err(|err| BootstrapError::IntegrityViolation {
                reason: format!("checkpoint_blob JSON invalide : {err}"),
            })?;
        if blob.mission_id != self.mission_id {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "mission_id du checkpoint '{}' diverge de resume-context '{}'",
                    blob.mission_id, self.mission_id
                ),
            });
        }
        if self.checkpoint_state == CheckpointState::WaitingHumanApproval {
            if self.action_id.as_deref() != Some(blob.action_id.as_str()) {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from("action_id du checkpoint diverge de resume-context"),
                });
            }
            if self.approval_request_id.as_deref() != Some(blob.approval_request_id.as_str()) {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "approval_request_id du checkpoint diverge de resume-context",
                    ),
                });
            }
            if self.action_canonical_digest.as_deref()
                != Some(blob.action_canonical_digest.as_str())
            {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "action_canonical_digest du checkpoint diverge de resume-context",
                    ),
                });
            }
            if self
                .approval_resolution
                .as_ref()
                .map(|r| r.previous_evaluation_id.as_str())
                != Some(blob.previous_evaluation_id.as_str())
            {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "previous_evaluation_id du checkpoint diverge de approval_resolution.previous_evaluation_id",
                    ),
                });
            }
        }
        Ok(blob)
    }
}

/// Issue fermée retournée par `POST /internal/v1/worker-missions/tool-proxy/execute`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ToolExecutionOutcome {
    /// Effet externe exécuté avec preuve.
    Executed,
    /// Issue inconnue réconciliable (`INV-035`) — jamais convertie en succès ni réessayée aveuglément.
    Unknown,
    /// Effet externe non exécuté.
    NotExecuted,
}

/// Requête fermée émise au plus une fois par Pod 2 vers `POST /internal/v1/worker-missions/tool-proxy/execute`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolProxyExecuteRequest {
    /// Identifiant de contrat (`aifm.worker.tool-proxy.execute.request.v2`).
    pub schema_version: String,
    /// UUID canonique de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique de la tentative Pod 2.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Identifiant `pod_uid` du Pod 2 (`^[A-Za-z0-9._:-]{8,128}$`).
    #[serde(deserialize_with = "deserialize_pod_uid")]
    pub pod_uid: String,
    /// UUID de l'action approuvée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub action_id: String,
    /// Nonce UUID à usage unique retourné par `/resume-context`.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub tool_proxy_execution_nonce: String,
    /// Empreinte `sha256:<64hex>` du reçu d'approbation retourné par `/resume-context`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub approval_receipt_digest: String,
    /// Identifiant fermé du connecteur `C15` (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    #[serde(deserialize_with = "deserialize_connector_id")]
    pub connector_id: String,
    /// Objet JSON expurgé de l'action (profondeur `<= 8`, `<= 64 KiB`, zéro token OAuth côté worker).
    pub action_payload: Value,
}

impl ToolProxyExecuteRequest {
    /// Construit et valide une requête fermée `POST /tool-proxy/execute`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si un champ ou `action_payload` viole le contrat.
    #[expect(
        clippy::too_many_arguments,
        reason = "Contrat fermé ToolProxyExecuteRequest OpenAPI v2"
    )]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        pod_uid: String,
        action_id: Uuid,
        tool_proxy_execution_nonce: Uuid,
        approval_receipt_digest: String,
        connector_id: String,
        action_payload: Value,
    ) -> Result<Self, BootstrapError> {
        let req = Self {
            schema_version: String::from(SCHEMA_TOOL_PROXY_EXECUTE_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            pod_uid,
            action_id: action_id.hyphenated().to_string(),
            tool_proxy_execution_nonce: tool_proxy_execution_nonce.hyphenated().to_string(),
            approval_receipt_digest,
            connector_id,
            action_payload,
        };
        req.validate()?;
        Ok(req)
    }

    /// Valide les bornes, l'objet `action_payload` (`<= 64 KiB`, profondeur `<= 8`, zéro secret)
    /// et la taille totale `<= 256 KiB`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas de violation.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_TOOL_PROXY_EXECUTE_REQUEST_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version tool-proxy requête inattendu '{}' (attendu '{SCHEMA_TOOL_PROXY_EXECUTE_REQUEST_V2}')",
                    self.schema_version
                ),
            });
        }
        require_canonical_uuid(&self.mission_id, "mission_id")?;
        require_canonical_uuid(&self.attempt_id, "attempt_id")?;
        require_canonical_uuid(&self.action_id, "action_id")?;
        require_canonical_uuid(
            &self.tool_proxy_execution_nonce,
            "tool_proxy_execution_nonce",
        )?;
        validate_pod_uid(&self.pod_uid, "pod_uid")?;
        validate_connector_id(&self.connector_id, "connector_id")?;
        parse_prefixed_sha256(&self.approval_receipt_digest).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("approval_receipt_digest invalide : {reason}"),
            }
        })?;
        validate_sanitized_action_payload(&self.action_payload)?;
        let _ = encode_bounded_utf8_request_with_limit(self, MAX_TOOL_PROXY_BYTES)?;
        Ok(())
    }
}

/// Réponse fermée retournée par `POST /internal/v1/worker-missions/tool-proxy/execute`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolProxyExecuteResponse {
    /// Identifiant de contrat (`aifm.worker.tool-proxy.execute.response.v2`).
    pub schema_version: String,
    /// UUID de corrélation retourné par C12.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub correlation_id: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative Pod 2.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID de l'action ciblée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub action_id: String,
    /// Identifiant du connecteur `C15`.
    #[serde(deserialize_with = "deserialize_connector_id")]
    pub connector_id: String,
    /// Issue fermée (`EXECUTED`, `UNKNOWN`, `NOT_EXECUTED`).
    pub outcome: ToolExecutionOutcome,
    /// UUID unique de l'exécution côté Tool Proxy `C15`.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub execution_id: String,
    /// Indique si cette réponse résulte d'un rejeu idempotent connu côté C15.
    pub replayed: bool,
    /// Indique si une issue `UNKNOWN` est réconciliable.
    pub reconcilable: bool,
    /// Résumé expurgé d'exécution (objet JSON sans secret OAuth).
    pub summary: Value,
}

/// Décode strictement une réponse `/llm-relay` (`aifm.worker.llm-relay.response.v2`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille, le JSON ou le contrat échoue.
pub fn decode_llm_relay_response_strict(
    raw_bytes: &[u8],
) -> Result<WorkerLlmRelayResponse, BootstrapError> {
    let resp: WorkerLlmRelayResponse =
        decode_strict_bounded(raw_bytes, MAX_LLM_RELAY_RESPONSE_BYTES, "llm-relay")?;
    resp.validate()
        .map_err(|err| BootstrapError::IntegrityViolation {
            reason: err.to_string(),
        })?;
    Ok(resp)
}

/// Décode strictement un reçu `/artifacts` (`aifm.worker.artifact.v2`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le corps dépasse `64 KiB` ou viole le schéma.
pub fn decode_artifact_receipt_strict(
    raw_bytes: &[u8],
) -> Result<WorkerArtifactReceipt, BootstrapError> {
    let receipt: WorkerArtifactReceipt =
        decode_strict_bounded(raw_bytes, MAX_ARTIFACT_RECEIPT_BYTES, "artifact-receipt")?;
    if receipt.schema_version != SCHEMA_ARTIFACT_RECEIPT_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version artifact-receipt inattendu '{}' (attendu '{SCHEMA_ARTIFACT_RECEIPT_V2}')",
                receipt.schema_version
            ),
        });
    }
    let _ = require_non_nil_canonical_uuid(&receipt.correlation_id, "correlation_id")?;
    Ok(receipt)
}

/// Décode strictement un reçu `/events` (`aifm.worker.event.v2`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] en cas de schéma ou `accepted != true`.
pub fn decode_event_receipt_strict(raw_bytes: &[u8]) -> Result<WorkerEventReceipt, BootstrapError> {
    let receipt: WorkerEventReceipt =
        decode_strict_bounded(raw_bytes, MAX_EVENT_REQUEST_BYTES, "event-receipt")?;
    if receipt.schema_version != SCHEMA_EVENT_RECEIPT_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version event-receipt inattendu '{}' (attendu '{SCHEMA_EVENT_RECEIPT_V2}')",
                receipt.schema_version
            ),
        });
    }
    let _ = require_non_nil_canonical_uuid(&receipt.correlation_id, "correlation_id")?;
    if receipt.sequence == 0 || receipt.sequence > MAX_EVENT_SEQUENCE {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "reçu /events avec sequence ({}) hors domaine 1..={MAX_EVENT_SEQUENCE}",
                receipt.sequence
            ),
        });
    }
    if !receipt.accepted {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("reçu /events avec accepted=false interdit par OpenAPI v2"),
        });
    }
    Ok(receipt)
}

/// Décode strictement un reçu `/checkpoint` (`aifm.worker.checkpoint.v2`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] en cas de schéma invalide.
pub fn decode_checkpoint_receipt_strict(
    raw_bytes: &[u8],
) -> Result<WorkerCheckpointReceipt, BootstrapError> {
    let receipt: WorkerCheckpointReceipt =
        decode_strict_bounded(raw_bytes, MAX_ARTIFACT_RECEIPT_BYTES, "checkpoint-receipt")?;
    if receipt.schema_version != SCHEMA_CHECKPOINT_RECEIPT_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version checkpoint-receipt inattendu '{}' (attendu '{SCHEMA_CHECKPOINT_RECEIPT_V2}')",
                receipt.schema_version
            ),
        });
    }
    let _ = require_non_nil_canonical_uuid(&receipt.correlation_id, "correlation_id")?;
    Ok(receipt)
}

/// Décode strictement une réponse `/resume-context` (`aifm.worker.resume.v2`) et vérifie
/// l'intégrité cryptographique de l'enveloppe et du payload Base64.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille, le JSON, le SHA-256 ou
/// les champs conditionnels d'approbation échouent.
pub fn decode_resume_context_strict(
    raw_bytes: &[u8],
) -> Result<WorkerResumeContext, BootstrapError> {
    let ctx: WorkerResumeContext =
        decode_strict_bounded(raw_bytes, MAX_RESUME_CONTEXT_BYTES, "resume-context")?;
    let _ = ctx.validate_envelope()?;
    Ok(ctx)
}

/// Décode strictement une réponse `POST /tool-proxy/execute` (`aifm.worker.tool-proxy.execute.response.v2`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le corps, le schéma ou `summary` est invalide.
pub fn decode_tool_proxy_response_strict(
    raw_bytes: &[u8],
) -> Result<ToolProxyExecuteResponse, BootstrapError> {
    let resp: ToolProxyExecuteResponse =
        decode_strict_bounded(raw_bytes, MAX_TOOL_PROXY_BYTES, "tool-proxy-response")?;
    if resp.schema_version != SCHEMA_TOOL_PROXY_EXECUTE_RESPONSE_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version tool-proxy inattendu '{}' (attendu '{SCHEMA_TOOL_PROXY_EXECUTE_RESPONSE_V2}')",
                resp.schema_version
            ),
        });
    }
    let _ = require_non_nil_canonical_uuid(&resp.correlation_id, "correlation_id")?;
    if !resp.summary.is_object() {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("tool-proxy response.summary doit être un objet JSON"),
        });
    }
    Ok(resp)
}

/// Décode strictement une enveloppe d'erreur fermée `ErrorResponse` v2 (`code`, `message`,
/// `correlation_id`, `retryable`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si l'enveloppe n'est pas conforme à `OpenAPI` v2.
pub fn decode_v2_error_strict(raw_bytes: &[u8]) -> Result<AifmV2ErrorResponse, BootstrapError> {
    if raw_bytes.is_empty() || raw_bytes.len() > 16 * 1024 {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("corps ErrorResponse v2 vide ou supérieur à 16 KiB"),
        });
    }
    let text = std::str::from_utf8(raw_bytes).map_err(|_| BootstrapError::IntegrityViolation {
        reason: String::from("corps ErrorResponse v2 non UTF-8"),
    })?;
    AifmV2ErrorResponse::decode_strict(text).map_err(|err| BootstrapError::IntegrityViolation {
        reason: err.to_string(),
    })
}

fn decode_checkpoint_b64_and_verify(
    payload_b64: &str,
    expected_digest: &str,
) -> Result<Vec<u8>, BootstrapError> {
    if payload_b64.is_empty() || payload_b64.len() > MAX_CHECKPOINT_BASE64_BYTES {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "checkpoint_payload_b64 hors bornes ({} octets, 1..={MAX_CHECKPOINT_BASE64_BYTES})",
                payload_b64.len()
            ),
        });
    }
    let raw = BASE64_STANDARD
        .decode(payload_b64.as_bytes())
        .map_err(|err| BootstrapError::IntegrityViolation {
            reason: format!("décodage base64 checkpoint échoué : {err}"),
        })?;
    if raw.is_empty() || raw.len() > MAX_CHECKPOINT_BLOB_BYTES {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "checkpoint décodé hors bornes ({} octets, 1..={MAX_CHECKPOINT_BLOB_BYTES})",
                raw.len()
            ),
        });
    }
    let computed = prefixed_sha256(&raw);
    if computed != expected_digest {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "checkpoint_digest divergent : calculé {computed}, déclaré {expected_digest}"
            ),
        });
    }
    Ok(raw)
}

/// Valide une URL HTTPS stricte (avec chemin optionnel, sans userinfo, query ni fragment).
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] si l'URL n'est pas HTTPS stricte ou contient des
/// identifiants, une query string ou un fragment.
pub fn validate_strict_https_endpoint_url(
    raw: &str,
    field_name: &str,
) -> Result<String, BootstrapError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} vide ou supérieur à 512 caractères"),
        });
    }
    let redacted = redact_url_for_audit(trimmed);
    let parsed = Url::parse(trimmed).map_err(|err| BootstrapError::ConfigValidation {
        reason: format!("{field_name} invalide ({redacted}) : {err}"),
    })?;
    if parsed.scheme() != "https" {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} exige HTTPS strict ({redacted})"),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} interdit userinfo/identifiants dans l'URL ({redacted})"),
        });
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} interdit query string et fragment ({redacted})"),
        });
    }
    let Some(host) = parsed.host_str() else {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} sans hôte valide ({redacted})"),
        });
    };
    if host.is_empty() || parsed.port() == Some(0) {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} avec hôte vide ou port 0 interdit ({redacted})"),
        });
    }
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare_host.parse::<std::net::IpAddr>()
        && unleash_protocol::is_forbidden_remote_ip(ip)
    {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "{field_name} interdit les adresses IP IMDS/link-local, non spécifiées, broadcast ou multicast ({redacted})"
            ),
        });
    }
    let origin = match parsed.port() {
        Some(port) => format!("https://{host}:{port}"),
        None => format!("https://{host}"),
    };
    let path = parsed.path();
    if path == "/" {
        Ok(origin)
    } else {
        Ok(format!("{origin}{path}"))
    }
}

/// Vérifie qu'un `StepId` respecte la grammaire `OpenAPI` `^[a-z0-9][a-z0-9._-]{0,63}$`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le format est violé.
pub fn validate_step_identifier(raw: &str, field_name: &str) -> Result<(), BootstrapError> {
    if !is_valid_step_or_provider_id(raw) {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} hors grammaire ^[a-z0-9][a-z0-9._-]{{0,63}}$"),
        });
    }
    Ok(())
}

/// Vérifie qu'un `ConnectorId` respecte la grammaire `OpenAPI` `^[a-z0-9][a-z0-9._-]{0,63}$`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le format est violé.
pub fn validate_connector_id(raw: &str, field_name: &str) -> Result<(), BootstrapError> {
    if !is_valid_step_or_provider_id(raw) {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} hors grammaire ^[a-z0-9][a-z0-9._-]{{0,63}}$"),
        });
    }
    Ok(())
}

/// Vérifie qu'un `PodUid` respecte la grammaire `OpenAPI` `^[A-Za-z0-9._:-]{8,128}$`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le format est violé.
pub fn validate_pod_uid(raw: &str, field_name: &str) -> Result<(), BootstrapError> {
    if raw.len() < 8
        || raw.len() > 128
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} hors grammaire ^[A-Za-z0-9._:-]{{8,128}}$"),
        });
    }
    Ok(())
}

/// Vérifie qu'un `EvaluationId` respecte la grammaire `OpenAPI` `^[A-Za-z0-9._:-]{1,128}$`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le format est violé.
pub fn validate_evaluation_id(raw: &str, field_name: &str) -> Result<(), BootstrapError> {
    if raw.is_empty()
        || raw.len() > 128
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} hors grammaire ^[A-Za-z0-9._:-]{{1,128}}$"),
        });
    }
    Ok(())
}

/// Vérifie qu'un `ApprovalRequestId` respecte `^appr_v1_[0-9a-f]{32}$` ou un UUID canonique minuscule non-nil.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le format est violé.
pub fn validate_approval_request_id(raw: &str, field_name: &str) -> Result<(), BootstrapError> {
    const NIL_UUID: &str = "00000000-0000-0000-0000-000000000000";
    if let Some(hex_part) = raw.strip_prefix("appr_v1_")
        && hex_part.len() == 32
        && hex_part
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Ok(());
    }
    if raw != NIL_UUID && is_canonical_lowercase_uuid(raw) {
        return Ok(());
    }
    Err(BootstrapError::IntegrityViolation {
        reason: format!(
            "{field_name} doit respecter appr_v1_<32hex> ou un UUID canonique minuscule non-nil"
        ),
    })
}

/// Vérifie qu'un en-tête `Idempotency-Key` respecte `^[!-~]{1,128}$`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le format est violé.
pub fn validate_idempotency_key(raw: &str) -> Result<(), BootstrapError> {
    if raw.is_empty() || raw.len() > 128 || !raw.bytes().all(|b| matches!(b, 0x21..=0x7e)) {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("Idempotency-Key doit respecter ^[!-~]{1,128}$"),
        });
    }
    Ok(())
}

/// Vérifie un nom de fichier d'artefact `^(?!.*\.\.)[A-Za-z0-9._ -]{1,128}$`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le nom est invalide ou contient `..`.
pub fn validate_artifact_filename(raw: &str) -> Result<(), BootstrapError> {
    if raw.is_empty()
        || raw.len() > 128
        || raw.contains("..")
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b' ' | b'-'))
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "filename artefact hors grammaire ^(?!.*\\.\\.)[A-Za-z0-9._ -]{1,128}$",
            ),
        });
    }
    Ok(())
}

/// Vérifie qu'un `mime_type` appartient au catalogue fermé `OpenAPI` v2.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le type MIME est hors catalogue.
pub fn validate_artifact_mime_type(raw: &str) -> Result<(), BootstrapError> {
    if matches!(
        raw,
        "text/plain" | "text/markdown" | "application/json" | "application/pdf" | "text/x-diff"
    ) {
        Ok(())
    } else {
        Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "mime_type artefact '{raw}' hors catalogue fermé (text/plain|text/markdown|application/json|application/pdf|text/x-diff)"
            ),
        })
    }
}

/// Vérifie qu'un statut d'événement respecte `^[A-Za-z0-9._-]{1,64}$`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le format est violé.
pub fn validate_event_status(raw: &str) -> Result<(), BootstrapError> {
    if raw.is_empty()
        || raw.len() > 64
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("status event hors grammaire ^[A-Za-z0-9._-]{1,64}$"),
        });
    }
    Ok(())
}

/// Vérifie qu'une clé de compteur `/events` respecte `^[a-z][a-z0-9_]{0,31}$`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le format est violé.
pub fn validate_counter_key(raw: &str) -> Result<(), BootstrapError> {
    let mut bytes = raw.bytes();
    let Some(first) = bytes.next() else {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("clé counter vide"),
        });
    };
    if raw.len() > 32
        || !first.is_ascii_lowercase()
        || !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("clé counter hors grammaire ^[a-z][a-z0-9_]{0,31}$"),
        });
    }
    Ok(())
}

/// Vérifie une `provenance.source_url` conforme à `^https://[A-Za-z0-9._:-]{1,255}(/[A-Za-z0-9._~:/@-]*)?$`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si l'URL est invalide ou dépasse 512 octets.
pub fn validate_provenance_source_url(raw: &str) -> Result<(), BootstrapError> {
    if raw.len() > 512 {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("provenance.source_url dépasse 512 octets"),
        });
    }
    let Some(rest) = raw.strip_prefix("https://") else {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("provenance.source_url doit débuter par https://"),
        });
    };
    let (host_part, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], Some(&rest[idx..])),
        None => (rest, None),
    };
    if host_part.is_empty()
        || host_part.len() > 255
        || !host_part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("hôte provenance.source_url invalide"),
        });
    }
    if let Some(path) = path_part
        && !path.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'~' | b':' | b'@' | b'-')
        })
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("chemin provenance.source_url invalide"),
        });
    }
    Ok(())
}

/// Vérifie qu'un texte court ne contient ni secret, ni identifiant URL, ni charge JSON brute (`INV-052`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] sans exposer le secret détecté.
pub fn validate_scrubbed_event_text(
    field_name: &str,
    raw: &str,
    max_chars: usize,
) -> Result<(), BootstrapError> {
    let char_len = raw.chars().count();
    if char_len == 0 || char_len > max_chars || raw.chars().all(is_python_whitespace) {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} vide, blanc ou supérieur à {max_chars} caractères"),
        });
    }
    if raw.chars().any(char::is_control) {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} interdit les caractères de contrôle"),
        });
    }
    if contains_url_userinfo(raw) || contains_sensitive_secret_marker(raw) {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "{field_name} refusé : marqueur de secret ou donnée privée brute détecté"
            ),
        });
    }
    let trimmed = raw.trim();
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "{field_name} refuse les charges JSON brutes (jalon synthétique uniquement)"
            ),
        });
    }
    Ok(())
}

fn contains_url_userinfo(value: &str) -> bool {
    let mut from = 0_usize;
    while let Some(rel) = value.get(from..).and_then(|s| s.find("://")) {
        let after = from + rel + 3;
        if let Some(rest) = value.get(after..) {
            let end = rest
                .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
                .unwrap_or(rest.len());
            if let Some(auth) = rest.get(..end)
                && auth.contains('@')
            {
                return true;
            }
        }
        from = after;
    }
    false
}

fn contains_sensitive_secret_marker(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    has_auth_scheme(&lower, "bearer")
        || has_auth_scheme(&lower, "basic")
        || lower.contains("-----begin ")
        || lower.contains("unleash_dev_")
        || lower.contains("raw_secret")
        || lower.contains("os-secret:")
        || has_kv_secret_marker(value)
        || has_token_prefix(&lower, "sk-")
        || has_token_prefix(&lower, "ya29.")
        || has_token_prefix(&lower, "ghp_")
        || has_token_prefix(&lower, "gho_")
        || has_token_prefix(&lower, "ghu_")
        || has_token_prefix(&lower, "ghs_")
        || has_token_prefix(&lower, "ghr_")
        || has_token_prefix(&lower, "github_pat_")
        || has_token_prefix(&lower, "xoxb-")
        || has_token_prefix(&lower, "xoxp-")
        || has_token_prefix(&lower, "xoxa-")
        || has_token_prefix(value, "AKIA")
        || has_token_prefix(value, "AIza")
}

fn has_auth_scheme(lower_haystack: &str, scheme: &str) -> bool {
    let mut from = 0_usize;
    while let Some(rel) = lower_haystack.get(from..).and_then(|s| s.find(scheme)) {
        let abs = from + rel;
        let before_ok = abs == 0
            || lower_haystack
                .as_bytes()
                .get(abs - 1)
                .is_some_and(|b| !b.is_ascii_alphanumeric());
        let after = abs + scheme.len();
        let after_ok = lower_haystack
            .as_bytes()
            .get(after)
            .is_some_and(u8::is_ascii_whitespace);
        if before_ok && after_ok {
            return true;
        }
        from = after;
    }
    false
}

fn has_token_prefix(haystack: &str, prefix: &str) -> bool {
    let mut from = 0_usize;
    while let Some(rel) = haystack.get(from..).and_then(|s| s.find(prefix)) {
        let abs = from + rel;
        let boundary_ok = abs == 0
            || haystack
                .as_bytes()
                .get(abs - 1)
                .is_some_and(|b| !b.is_ascii_alphanumeric());
        if boundary_ok {
            return true;
        }
        from = abs + prefix.len();
    }
    false
}

fn has_kv_secret_marker(value: &str) -> bool {
    for (idx, ch) in value.char_indices() {
        if ch != '=' && ch != ':' {
            continue;
        }
        let Some(before) = value.get(..idx) else {
            continue;
        };
        let trimmed = before.trim_end_matches([' ', '\t', '"', '\'']);
        let start = trimmed
            .char_indices()
            .rfind(|&(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
            .map_or(0, |(pos, c)| pos + c.len_utf8());
        if let Some(key) = trimmed.get(start..)
            && is_forbidden_secret_key(key)
        {
            return true;
        }
    }
    false
}

fn is_forbidden_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    let normalized = lower.replace(['-', '.'], "_");
    if matches!(
        normalized.as_str(),
        "password"
            | "passwd"
            | "passphrase"
            | "secret"
            | "client_secret"
            | "token"
            | "access_token"
            | "refresh_token"
            | "bearer_token"
            | "id_token"
            | "oauth_token"
            | "oauth_access"
            | "oauth_refresh"
            | "auth_token"
            | "provider_key"
            | "openrouter_key"
            | "openai_key"
            | "byom_secret"
            | "secret_key"
            | "api_key"
            | "apikey"
            | "private_key"
            | "authorization"
            | "cookie"
            | "raw_body"
            | "raw_document"
    ) {
        return true;
    }
    let parts: Vec<&str> = normalized.split('_').filter(|s| !s.is_empty()).collect();
    parts.windows(2).any(|pair| {
        matches!(
            (pair.first().copied(), pair.get(1).copied()),
            (
                Some(
                    "api"
                        | "private"
                        | "signing"
                        | "hmac"
                        | "encryption"
                        | "master"
                        | "access"
                        | "secret"
                        | "ssh"
                        | "auth"
                ),
                Some("key")
            ) | (Some("auth"), Some("header"))
                | (Some("bearer" | "o"), Some("auth"))
                | (Some("set"), Some("cookie"))
        )
    })
}

fn deserialize_step_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_step_identifier(&raw, "step_id").map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_connector_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_connector_id(&raw, "connector_id").map_err(de::Error::custom)?;
    Ok(raw)
}

pub(crate) fn deserialize_pod_uid<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_pod_uid(&raw, "pod_uid").map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_evaluation_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_evaluation_id(&raw, "previous_evaluation_id").map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_artifact_filename<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_artifact_filename(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_artifact_mime_type<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_artifact_mime_type(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_artifact_byte_len<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let val = u64::deserialize(deserializer)?;
    if val == 0 {
        return Err(de::Error::custom("byte_length doit être >= 1"));
    }
    Ok(val)
}

fn deserialize_event_sequence<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let val = u64::deserialize(deserializer)?;
    if val == 0 || val > MAX_EVENT_SEQUENCE {
        return Err(de::Error::custom(format!(
            "sequence event hors bornes : attendu 1..={MAX_EVENT_SEQUENCE} (i32::MAX), reçu {val}"
        )));
    }
    Ok(val)
}

fn deserialize_event_status<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_event_status(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_progress_percent<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: Deserializer<'de>,
{
    let val = u8::deserialize(deserializer)?;
    if val > 100 {
        return Err(de::Error::custom("progress_percent doit être <= 100"));
    }
    Ok(val)
}

/// Construit une carte d'attributs JSON canonique pour `action_payload` sans champ inconnu.
#[must_use]
pub fn sanitize_empty_action_payload(payload: Option<Value>) -> Value {
    payload.unwrap_or_else(|| Value::Object(serde_json::Map::new()))
}

/// Vérifie qu'un `action_payload` destiné au Tool Proxy `C15` est un objet JSON de profondeur
/// `<= 8`, de taille canonique `<= 64 KiB`, et ne contient aucun secret ou token OAuth (`INV-052`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si un secret, type non-objet, profondeur > 8
/// ou dépassement > 64 KiB est détecté.
pub fn validate_sanitized_action_payload(payload: &Value) -> Result<(), BootstrapError> {
    if !payload.is_object() {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("action_payload doit être un objet JSON"),
        });
    }
    let mut stack = vec![(0_usize, payload)];
    while let Some((depth, node)) = stack.pop() {
        if depth > 8 {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from("profondeur action_payload excessive (> 8)"),
            });
        }
        match node {
            Value::String(text) => {
                if contains_url_userinfo(text) || contains_sensitive_secret_marker(text) {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from(
                            "marqueur de secret ou credential interdit dans action_payload",
                        ),
                    });
                }
            }
            Value::Array(items) => {
                for item in items {
                    stack.push((depth + 1, item));
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    if is_forbidden_secret_key(k) {
                        return Err(BootstrapError::IntegrityViolation {
                            reason: format!(
                                "clé sensible '{k}' interdite dans action_payload worker"
                            ),
                        });
                    }
                    stack.push((depth + 1, v));
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    let canonical = canonical_utf8_json_bytes(payload)?;
    if canonical.len() > MAX_ACTION_PAYLOAD_BYTES {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "action_payload dépasse le plafond de {MAX_ACTION_PAYLOAD_BYTES} octets ({})",
                canonical.len()
            ),
        });
    }
    Ok(())
}

/// Résout l'identifiant canonique `UUID` d'une chaîne validée.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si l'UUID n'est pas canonique minuscule.
pub fn require_canonical_uuid(raw: &str, field_name: &str) -> Result<Uuid, BootstrapError> {
    parse_canonical_uuid(raw).map_err(|reason| BootstrapError::IntegrityViolation {
        reason: format!("{field_name} invalide : {reason}"),
    })
}

/// Parse un UUID canonique minuscule non-nil et retourne [`BootstrapError::IntegrityViolation`] sinon.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si l'UUID est malformé ou nil.
pub fn require_non_nil_canonical_uuid(raw: &str, field_name: &str) -> Result<Uuid, BootstrapError> {
    let parsed = require_canonical_uuid(raw, field_name)?;
    if parsed.is_nil() {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} invalide : UUID nil interdit"),
        });
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{
        SCHEMA_MANIFEST_V1, SCHEMA_MANIFEST_V2, WorkerMissionManifest, WorkerModelPolicy,
        decode_manifest_strict,
    };

    #[test]
    fn manifest_v2_parses_all_five_mission_kinds_and_v1_defaults_to_commit_review() {
        let content = b"{\"schema_version\":\"unleash.workflow.v1.2\"}";
        let b64 = BASE64_STANDARD.encode(content);
        let digest = prefixed_sha256(content);

        let v1_json = serde_json::json!({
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
                "policy_digest": format!("sha256:{}", "a".repeat(64)),
                "image_digest": format!("sha256:{}", "b".repeat(64)),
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
        });
        let v1_manifest: WorkerMissionManifest =
            decode_manifest_strict(v1_json.to_string().as_bytes()).unwrap();
        assert_eq!(
            v1_manifest.effective_mission_kind(),
            MissionKind::CommitReview
        );
        assert!(!v1_manifest.is_v2());

        for (kind_str, expected_kind) in [
            ("workflow_run", MissionKind::WorkflowRun),
            ("automation_replay", MissionKind::AutomationReplay),
            ("code_diagnostic_j05", MissionKind::CodeDiagnosticJ05),
            ("web_research", MissionKind::WebResearch),
            ("commit_review", MissionKind::CommitReview),
        ] {
            let mut v2 = v1_json.clone();
            {
                let obj = v2.as_object_mut().unwrap();
                obj.insert(
                    String::from("schema_version"),
                    Value::String(String::from(SCHEMA_MANIFEST_V2)),
                );
                obj.insert(
                    String::from("mission_kind"),
                    Value::String(String::from(kind_str)),
                );
                obj.insert(String::from("allow_external"), Value::Bool(false));
                obj.insert(
                    String::from("model_policy"),
                    Value::String(String::from("local_only")),
                );
                obj.insert(
                    String::from("egress_profile"),
                    Value::String(String::from("connect_permits")),
                );
            }
            let m = decode_manifest_strict(v2.to_string().as_bytes()).unwrap();
            assert_eq!(m.effective_mission_kind(), expected_kind);
            assert_eq!(m.allow_external, Some(false));
            assert_eq!(m.model_policy, Some(WorkerModelPolicy::LocalOnly));
            assert_eq!(m.egress_profile.as_deref(), Some("connect_permits"));
            assert!(m.is_v2());
        }
    }

    #[test]
    fn event_publish_v2_enforces_openapi_bounds_and_approval_required_rule() {
        let m = Uuid::from_u128(0x1111_0000_4000_8000_0000_0000_0000_0001);
        let a = Uuid::from_u128(0x2222_0000_4000_8000_0000_0000_0000_0002);

        let ok = WorkerEventRequest::new(
            m,
            a,
            1,
            WorkerEventKind::StepProgress,
            String::from("step-erp-write"),
            String::from("RUNNING"),
            50,
            None,
            Some(BTreeMap::from([(String::from("steps_completed"), 1)])),
        )
        .unwrap();
        assert_eq!(ok.schema_version, "aifm.worker.event.publish.v2");

        // APPROVAL_REQUIRED without approval_request_id -> rejected
        assert!(
            WorkerEventRequest::new(
                m,
                a,
                2,
                WorkerEventKind::ApprovalRequired,
                String::from("step-erp-write"),
                String::from("WAITING"),
                50,
                None,
                None,
            )
            .is_err()
        );

        // APPROVAL_REQUIRED with valid appr_v1_<32hex> -> accepted
        assert!(
            WorkerEventRequest::new(
                m,
                a,
                2,
                WorkerEventKind::ApprovalRequired,
                String::from("step-erp-write"),
                String::from("WAITING"),
                50,
                Some(format!("appr_v1_{}", "a".repeat(32))),
                None,
            )
            .is_ok()
        );

        // progress_percent > 100 -> rejected
        assert!(
            WorkerEventRequest::new(
                m,
                a,
                3,
                WorkerEventKind::StepProgress,
                String::from("step-1"),
                String::from("RUNNING"),
                101,
                None,
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn artifact_submit_v2_enforces_4mib_cap_mime_catalog_and_sha256() {
        let m = Uuid::from_u128(0x1111_0000_4000_8000_0000_0000_0000_0001);
        let a = Uuid::from_u128(0x2222_0000_4000_8000_0000_0000_0000_0002);
        let big = vec![b'A'; 96 * 1024];
        let mut req = WorkerArtifactRequest::new(
            m,
            a,
            String::from("synthesize"),
            ArtifactKind::Report,
            String::from("triple-stack-report.md"),
            String::from("text/markdown"),
            &big,
            Some(ArtifactProvenance {
                source_url: Some(String::from("https://example.invalid/doc")),
                fetched_at: Some(String::from("2026-12-07T10:00:00Z")),
                source_digest: Some(prefixed_sha256(b"src")),
            }),
        )
        .unwrap();
        assert_eq!(req.schema_version, "aifm.worker.artifact.submit.v2");
        assert_eq!(req.validate_and_decode_bytes().unwrap().len(), 96 * 1024);

        req.sha256 = format!("sha256:{}", "0".repeat(64));
        assert!(req.validate_and_decode_bytes().is_err());

        // Oversized > 4 MiB -> rejected
        let oversized = vec![b'B'; MAX_ARTIFACT_PAYLOAD_BYTES + 1];
        assert!(
            WorkerArtifactRequest::new(
                m,
                a,
                String::from("step-1"),
                ArtifactKind::Report,
                String::from("big.txt"),
                String::from("text/plain"),
                &oversized,
                None,
            )
            .is_err()
        );

        // Unsupported MIME -> rejected
        assert!(
            WorkerArtifactRequest::new(
                m,
                a,
                String::from("step-1"),
                ArtifactKind::Report,
                String::from("bin.dat"),
                String::from("application/octet-stream"),
                b"hello",
                None,
            )
            .is_err()
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn checkpoint_and_resume_context_correlate_three_distinct_guardport_ids() {
        let m = Uuid::from_u128(0x1111_0000_4000_8000_0000_0000_0000_0001);
        let a1 = Uuid::from_u128(0x2221_0000_4000_8000_0000_0000_0000_0001);
        let a2 = Uuid::from_u128(0x2222_0000_4000_8000_0000_0000_0000_0002);
        let action_id = Uuid::from_u128(0x4444_0000_4000_8000_0000_0000_0000_0004);
        let corr_id = Uuid::from_u128(0x5555_0000_4000_8000_0000_0000_0000_0005);
        let approval_id = Uuid::from_u128(0x6666_0000_4000_8000_0000_0000_0000_0006);
        let nonce = Uuid::from_u128(0x7777_0000_4000_8000_0000_0000_0000_0007);
        let approval_req_id = format!("appr_v1_{}", "a".repeat(32));
        let prev_eval_id = Uuid::from_u128(0x8888_0000_4000_8000_0000_0000_0000_0008)
            .hyphenated()
            .to_string();
        let action_digest = format!("sha256:{}", "c".repeat(64));
        let guard_digest = format!("sha256:{}", "d".repeat(64));

        let blob = SuspendedCheckpointBlob {
            schema_version: String::from(SCHEMA_CHECKPOINT_BLOB_V2),
            mission_id: m.hyphenated().to_string(),
            attempt_id: Some(a1.hyphenated().to_string()),
            mission_kind: Some(MissionKind::WorkflowRun),
            run_id: None,
            step_id: Some(String::from("step-erp-write")),
            approval_request_id: approval_req_id.clone(),
            action_id: action_id.hyphenated().to_string(),
            previous_evaluation_id: prev_eval_id.clone(),
            action_canonical_digest: action_digest.clone(),
            guard_approval_digest: Some(guard_digest.clone()),
            approval_expires_at: Some(1_893_456_000),
            connector_id: Some(String::from("erp-connector")),
            action_verb: Some(String::from("erp.order_calibration")),
            target_scope: Some(String::from("project:demo")),
            action_payload: Some(serde_json::json!({ "sensor": "H25", "qty": 4 })),
            local_state_cursor: None,
            last_event_sequence: Some(2),
            tenant_id: None,
            data_workspace_id: None,
        };
        let (b64, ckpt_digest) = blob.to_canonical_b64_with_digest().unwrap();

        let ckpt_req = WorkerCheckpointRequest::new_waiting_approval(
            m,
            a1,
            String::from("step-erp-write"),
            b64.clone(),
            ckpt_digest.clone(),
            approval_req_id.clone(),
            action_id,
            prev_eval_id.clone(),
            action_digest.clone(),
            Some(guard_digest.clone()),
            Some(1_893_456_000),
        )
        .unwrap();
        assert_eq!(ckpt_req.schema_version, "aifm.worker.checkpoint.save.v2");

        // PAUSED_RETRYABLE omits all 6 approval fields
        let paused = WorkerCheckpointRequest::new_paused_retryable(
            m,
            a1,
            String::from("step-retry"),
            b64.clone(),
            ckpt_digest.clone(),
        )
        .unwrap();
        let paused_json = serde_json::to_value(&paused).unwrap();
        for forbidden in [
            "approval_request_id",
            "action_id",
            "previous_evaluation_id",
            "action_canonical_digest",
            "guard_approval_digest",
            "approval_expires_at",
        ] {
            assert!(paused_json.get(forbidden).is_none());
        }

        // ResumeContextResponse with nested ApprovalResolutionV1_1 and 3 distinct IDs!
        let ctx_val = serde_json::json!({
            "schema_version": SCHEMA_RESUME_CONTEXT_V2,
            "correlation_id": corr_id.hyphenated().to_string(),
            "mission_id": m.hyphenated().to_string(),
            "attempt_id": a2.hyphenated().to_string(),
            "checkpoint_state": "WAITING_HUMAN_APPROVAL",
            "checkpoint_digest": ckpt_digest,
            "checkpoint_payload_b64": b64,
            "approval_request_id": approval_req_id,
            "action_id": action_id.hyphenated().to_string(),
            "action_canonical_digest": action_digest,
            "approval_receipt_digest": format!("sha256:{}", "e".repeat(64)),
            "approval_resolution": {
                "approval_id": approval_id.hyphenated().to_string(),
                "previous_evaluation_id": prev_eval_id,
                "decision": "approved",
                "actor_id": "user:louis",
                "decided_at_ms": 1_767_225_600_000_i64,
                "approval_digest": guard_digest
            },
            "tool_proxy_execution_nonce": nonce.hyphenated().to_string()
        });
        let ctx = decode_resume_context_strict(ctx_val.to_string().as_bytes()).unwrap();
        let decoded_blob = ctx.validate_suspended_blob().unwrap();
        assert_eq!(decoded_blob.connector_id.as_deref(), Some("erp-connector"));

        // Tampered previous_evaluation_id -> rejected
        let mut bad_eval = ctx_val.clone();
        if let Some(res_obj) = bad_eval
            .as_object_mut()
            .and_then(|o| o.get_mut("approval_resolution"))
            .and_then(Value::as_object_mut)
        {
            res_obj.insert(
                String::from("previous_evaluation_id"),
                Value::String(String::from("eval-other-123")),
            );
        }
        let parsed_bad = decode_resume_context_strict(bad_eval.to_string().as_bytes()).unwrap();
        assert!(parsed_bad.validate_suspended_blob().is_err());

        // Tampered checkpoint_digest -> rejected at decode
        let mut tampered_sha = ctx_val;
        if let Some(obj) = tampered_sha.as_object_mut() {
            obj.insert(
                String::from("checkpoint_digest"),
                Value::String(format!("sha256:{}", "f".repeat(64))),
            );
        }
        assert!(decode_resume_context_strict(tampered_sha.to_string().as_bytes()).is_err());
    }

    #[test]
    fn opus_070_checkpoint_request_admits_c15_display_fields() {
        // AIFM C12 (v2_ops.rs handle_save_checkpoint) accepts these three keys; Unleash must emit & admit them.
        let wire = serde_json::json!({
            "schema_version": "aifm.worker.checkpoint.save.v2",
            "mission_id": "11110000-4000-8000-0000-000000000001",
            "attempt_id": "22210000-4000-8000-0000-000000000001",
            "step_id": "step-erp-write",
            "checkpoint_state": "WAITING_HUMAN_APPROVAL",
            "checkpoint_digest": format!("sha256:{}", "c".repeat(64)),
            "checkpoint_payload_b64": "e30=",
            "connector_id": "erp",
            "tool_name": "erp.order_calibration",
            "action_summary": "project:demo"
        });
        let parsed = serde_json::from_value::<WorkerCheckpointRequest>(wire);
        assert!(parsed.is_ok(), "{parsed:?}");
    }

    fn sample_c15_checkpoint_blob(
        m: Uuid,
        a1: Uuid,
        action_id: Uuid,
        approval_req_id: &str,
        prev_eval_id: &str,
        action_digest: &str,
    ) -> SuspendedCheckpointBlob {
        SuspendedCheckpointBlob {
            schema_version: String::from(SCHEMA_CHECKPOINT_BLOB_V2),
            mission_id: m.hyphenated().to_string(),
            attempt_id: Some(a1.hyphenated().to_string()),
            mission_kind: Some(MissionKind::WorkflowRun),
            run_id: None,
            step_id: Some(String::from("step-erp-write")),
            approval_request_id: approval_req_id.to_owned(),
            action_id: action_id.hyphenated().to_string(),
            previous_evaluation_id: prev_eval_id.to_owned(),
            action_canonical_digest: action_digest.to_owned(),
            guard_approval_digest: None,
            approval_expires_at: None,
            connector_id: Some(String::from("erp")),
            action_verb: Some(String::from("erp.order_calibration")),
            target_scope: Some(String::from(" project:demo ")),
            action_payload: Some(serde_json::json!({ "sensor": "H25", "qty": 4 })),
            local_state_cursor: None,
            last_event_sequence: Some(2),
            tenant_id: None,
            data_workspace_id: None,
        }
    }

    #[test]
    fn opus_070_checkpoint_request_carries_sealed_c15_action_display() {
        let m = Uuid::from_u128(0x1111_0000_4000_8000_0000_0000_0000_0001);
        let a1 = Uuid::from_u128(0x2221_0000_4000_8000_0000_0000_0000_0001);
        let action_id = Uuid::from_u128(0x4444_0000_4000_8000_0000_0000_0000_0004);
        let approval_req_id = format!("appr_v1_{}", "a".repeat(32));
        let prev_eval_id = String::from("eval-phase1-0001");
        let action_digest = format!("sha256:{}", "c".repeat(64));
        let blob = sample_c15_checkpoint_blob(
            m,
            a1,
            action_id,
            &approval_req_id,
            &prev_eval_id,
            &action_digest,
        );
        let (b64, digest) = blob.to_canonical_b64_with_digest().unwrap();
        let req = WorkerCheckpointRequest::new_waiting_approval(
            m,
            a1,
            String::from("step-erp-write"),
            b64,
            digest,
            approval_req_id,
            action_id,
            prev_eval_id,
            action_digest,
            None,
            None,
        )
        .unwrap()
        .with_c15_action_display(&blob)
        .unwrap();
        let req_json = serde_json::to_value(&req).unwrap();
        for (key, want) in [
            ("connector_id", "erp"),
            ("tool_name", "erp.order_calibration"),
            ("action_summary", "project:demo"),
        ] {
            assert_eq!(
                req_json.get(key).and_then(Value::as_str),
                Some(want),
                "{key}"
            );
        }
    }

    #[test]
    fn opus_070_checkpoint_request_rejects_incomplete_invalid_or_paused_display_fields() {
        let m = Uuid::from_u128(0x1111_0000_4000_8000_0000_0000_0000_0001);
        let a1 = Uuid::from_u128(0x2221_0000_4000_8000_0000_0000_0000_0001);
        let action_id = Uuid::from_u128(0x4444_0000_4000_8000_0000_0000_0000_0004);
        let approval_req_id = format!("appr_v1_{}", "a".repeat(32));
        let prev_eval_id = String::from("eval-phase1-0001");
        let action_digest = format!("sha256:{}", "c".repeat(64));
        let base_blob = sample_c15_checkpoint_blob(
            m,
            a1,
            action_id,
            &approval_req_id,
            &prev_eval_id,
            &action_digest,
        );
        let build = |blob: &SuspendedCheckpointBlob| {
            let (b64, digest) = blob.to_canonical_b64_with_digest()?;
            WorkerCheckpointRequest::new_waiting_approval(
                m,
                a1,
                String::from("step-erp-write"),
                b64,
                digest,
                approval_req_id.clone(),
                action_id,
                prev_eval_id.clone(),
                action_digest.clone(),
                None,
                None,
            )?
            .with_c15_action_display(blob)
        };
        let bad_cases: [fn(&mut SuspendedCheckpointBlob); 12] = [
            |b| b.connector_id = None,
            |b| b.action_verb = None,
            |b| b.target_scope = None,
            |b| b.connector_id = Some(String::from("erp prod")),
            |b| b.connector_id = Some(String::new()),
            |b| b.action_verb = Some(String::from("rm -rf /")),
            |b| b.action_verb = Some(String::new()),
            |b| b.target_scope = Some(String::from("   ")),
            |b| b.target_scope = Some(String::from("a\u{7}b")),
            |b| b.target_scope = Some("x".repeat(513)),
            |b| b.target_scope = Some(String::from("Authorization: Bearer abcdefghijklmnop")),
            |b| b.target_scope = Some(String::from("{\"raw\":\"json\"}")),
        ];
        for mutate in bad_cases {
            let mut bad = base_blob.clone();
            mutate(&mut bad);
            assert!(matches!(
                build(&bad),
                Err(BootstrapError::IntegrityViolation { .. })
            ));
        }

        let (b64, digest) = base_blob.to_canonical_b64_with_digest().unwrap();
        let paused = WorkerCheckpointRequest::new_paused_retryable(
            m,
            a1,
            String::from("step-erp-write"),
            b64,
            digest,
        )
        .unwrap();
        assert!(paused.clone().with_c15_action_display(&base_blob).is_err());
        for set_field in [
            (|r: &mut WorkerCheckpointRequest| r.connector_id = Some(String::from("erp")))
                as fn(&mut WorkerCheckpointRequest),
            |r| r.tool_name = Some(String::from("erp.order_calibration")),
            |r| r.action_summary = Some(String::from("project:demo")),
        ] {
            let mut bad_paused = paused.clone();
            set_field(&mut bad_paused);
            assert!(bad_paused.validate().is_err());
        }
    }
}
