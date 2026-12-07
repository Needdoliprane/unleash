// SPDX-License-Identifier: Apache-2.0
//! Structures wire fermées `worker-missions.v2` (`ADR-25`) :
//! relais LLM `C14` Zero-Secret, artefacts structurés `C07`, événements bornés `C12/C21`,
//! checkpoint/reprise `GuardPort v1.1 (approval_v1)` et exécution Tool Proxy `C15`.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unleash_platform::redact_url_for_audit;
use unleash_protocol::from_json_str_strict;
use url::Url;
use uuid::Uuid;

use crate::error::BootstrapError;
use crate::wire::{
    MissionKind, canonical_ascii_json_bytes, decode_strict_bounded, deserialize_canonical_uuid,
    deserialize_non_blank_id, deserialize_positive_i64, deserialize_prefixed_sha256,
    encode_bounded_request_with_limit, is_python_whitespace, parse_canonical_uuid,
    parse_prefixed_sha256, prefixed_sha256, validate_workflow_name,
};

/// Version de schéma de la requête `POST /internal/v1/worker-missions/llm-relay`.
pub const SCHEMA_LLM_RELAY_REQUEST_V2: &str = "aifm.worker-llm-relay-request.v2";

/// Version de schéma de la réponse `POST /internal/v1/worker-missions/llm-relay`.
pub const SCHEMA_LLM_RELAY_RESPONSE_V2: &str = "aifm.worker-llm-relay-response.v2";

/// Version de schéma de la requête `POST /internal/v1/worker-missions/artifacts`.
pub const SCHEMA_ARTIFACT_REQUEST_V2: &str = "aifm.worker-artifact-request.v2";

/// Version de schéma de la requête `POST /internal/v1/worker-missions/artifacts/read`.
pub const SCHEMA_ARTIFACT_READ_REQUEST_V2: &str = "aifm.worker-artifact-read.v2";

/// Version de schéma du reçu durable retourné par `/artifacts` et `/artifacts/read`.
pub const SCHEMA_ARTIFACT_RECEIPT_V2: &str = "aifm.worker-artifact-receipt.v2";

/// Version de schéma de la requête `POST /internal/v1/worker-missions/events`.
pub const SCHEMA_EVENT_REQUEST_V2: &str = "aifm.worker-event-request.v2";

/// Version de schéma du reçu retourné par `/events`.
pub const SCHEMA_EVENT_RECEIPT_V2: &str = "aifm.worker-event-receipt.v2";

/// Version de schéma de la requête `POST /internal/v1/worker-missions/checkpoint`.
pub const SCHEMA_CHECKPOINT_REQUEST_V2: &str = "aifm.worker-checkpoint-request.v2";

/// Version de schéma du reçu durable retourné par `/checkpoint`.
pub const SCHEMA_CHECKPOINT_RECEIPT_V2: &str = "aifm.worker-checkpoint-receipt.v2";

/// Version de schéma du blob canonique persisté dans un checkpoint suspendu.
pub const SCHEMA_CHECKPOINT_BLOB_V2: &str = "unleash.aifm-checkpoint-blob.v2";

/// Version de schéma de la requête `POST /internal/v1/worker-missions/resume-context`.
pub const SCHEMA_RESUME_CONTEXT_REQUEST_V2: &str = "aifm.worker-resume-context-request.v2";

/// Version de schéma de la réponse vérifiée retournée par `/resume-context`.
pub const SCHEMA_RESUME_CONTEXT_V2: &str = "aifm.worker-resume-context.v2";

/// Version de schéma de la requête d'exécution unique vers le Tool Proxy `C15`.
pub const SCHEMA_TOOL_PROXY_EXECUTE_REQUEST_V1: &str = "aifm.tool-proxy-execute-request.v1";

/// Version de schéma de la réponse d'exécution unique retournée par le Tool Proxy `C15`.
pub const SCHEMA_TOOL_PROXY_EXECUTE_RESPONSE_V1: &str = "aifm.tool-proxy-execute-response.v1";

/// Statut nominal du reçu durable de dépôt d'artefact `C07`.
pub const STATUS_WORKER_ARTIFACT_RECORDED: &str = "WORKER_ARTIFACT_RECORDED";

/// Statut nominal du reçu de publication d'événement jalon `C12/C21`.
pub const STATUS_WORKER_EVENT_RECORDED: &str = "WORKER_EVENT_RECORDED";

/// Statut nominal du reçu durable de checkpoint suspendu.
pub const STATUS_WORKER_CHECKPOINT_RECORDED: &str = "WORKER_CHECKPOINT_RECORDED";

/// État nominal d'un checkpoint suspendu en attente d'approbation humaine (`GuardPort v1.1`).
pub const CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL: &str = "WAITING_HUMAN_APPROVAL";

/// Statut nominal retourné par le Tool Proxy `C15` après exécution unique.
pub const STATUS_TOOL_PROXY_EXECUTED: &str = "EXECUTED";

/// Code `409` retourné par `/artifacts/read` lorsque l'artefact n'a pas encore été persisté.
pub const ERR_ARTIFACT_NOT_RECORDED: &str = "ARTIFACT_NOT_RECORDED";

/// Code `409` retourné par `/artifacts` ou `/artifacts/read` en cas de conflit durable.
pub const ERR_ARTIFACT_CONFLICT: &str = "ARTIFACT_CONFLICT";

/// Plafond strict en octets pour une requête `/llm-relay` (`256 KiB`).
pub const MAX_LLM_RELAY_REQUEST_BYTES: usize = 256 * 1024;

/// Plafond strict en octets pour une réponse `/llm-relay` (`256 KiB`).
pub const MAX_LLM_RELAY_RESPONSE_BYTES: usize = 256 * 1024;

/// Nombre maximal de messages dans une requête `/llm-relay`.
pub const MAX_LLM_MESSAGES: usize = 128;

/// Nombre maximal de caractères par message dans `/llm-relay`.
pub const MAX_LLM_MESSAGE_CHARS: usize = 65_536;

/// Plafond maximal de jetons en sortie demandés à `/llm-relay`.
pub const MAX_LLM_OUTPUT_TOKENS: u32 = 131_072;

/// Plafond strict des octets bruts d'un artefact déposé vers `C07` (`16 MiB`).
pub const MAX_ARTIFACT_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

/// Plafond encodé Base64 pour [`MAX_ARTIFACT_PAYLOAD_BYTES`].
pub const MAX_ARTIFACT_BASE64_BYTES: usize = MAX_ARTIFACT_PAYLOAD_BYTES.div_ceil(3) * 4;

/// Plafond strict en octets JSON canoniques pour la requête `POST /artifacts` (`24 MiB`).
pub const MAX_ARTIFACT_REQUEST_BYTES: usize = 24 * 1024 * 1024;

/// Plafond strict en octets pour la réponse reçu de `/artifacts` et `/artifacts/read` (`64 KiB`).
pub const MAX_ARTIFACT_RECEIPT_BYTES: usize = 65_536;

/// Plafond strict en octets JSON canoniques pour `POST /events` (`8 KiB`).
pub const MAX_EVENT_REQUEST_BYTES: usize = 8_192;

/// Plafond strict en octets pour le blob d'un checkpoint suspendu (`1 MiB`).
pub const MAX_CHECKPOINT_BLOB_BYTES: usize = 1_048_576;

/// Plafond strict en octets JSON canoniques pour `POST /checkpoint` (`1.5 MiB`).
pub const MAX_CHECKPOINT_REQUEST_BYTES: usize = 1_572_864;

/// Plafond strict en octets pour la réponse `POST /resume-context` (`1.5 MiB`).
pub const MAX_RESUME_CONTEXT_BYTES: usize = 1_572_864;

/// Plafond strict en octets pour les appels vers le Tool Proxy `C15` (`256 KiB`).
pub const MAX_TOOL_PROXY_BYTES: usize = 256 * 1024;

/// Rôle fermé d'un message transmis au relais LLM `C14`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmMessageRole {
    /// Consigne système non secrète.
    System,
    /// Invite utilisateur / contexte de tâche.
    User,
    /// Réponse précédente de l'assistant.
    Assistant,
}

/// Message fermé transmis dans une requête `POST /internal/v1/worker-missions/llm-relay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmRelayMessage {
    /// Rôle fermé du message.
    pub role: LlmMessageRole,
    /// Contenu textuel non vide (`1..=65 536` caractères).
    #[serde(deserialize_with = "deserialize_llm_message_content")]
    pub content: String,
}

/// Raison de fin fermée retournée par le relais LLM `C14`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmFinishReason {
    /// Fin naturelle du modèle.
    Stop,
    /// Plafond `max_output_tokens` atteint.
    Length,
    /// Filtrage de contenu appliqué.
    ContentFilter,
}

/// Reçu technique d'usage `C11` retourné par le relais LLM `C14` (`engine-api-v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerLlmUsageReceipt {
    /// Identifiant immuable du reçu d'usage (`1..=128` ASCII `[!-~]`).
    #[serde(deserialize_with = "deserialize_printable_token")]
    pub receipt_id: String,
    /// Identifiant effectif du modèle exécuté par `C14` (`1..=128`).
    #[serde(deserialize_with = "deserialize_non_blank_128")]
    pub model_id: String,
    /// Jetons d'entrée consommés.
    pub input_tokens: u64,
    /// Jetons de sortie générés.
    pub output_tokens: u64,
    /// Durée d'inférence en millisecondes.
    pub duration_ms: u64,
    /// Coût technique optionnel en micro-USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_microusd: Option<u64>,
}

/// Alias canonique du reçu d'usage `C11` retourné par `/llm-relay`.
pub type UsageReceipt = WorkerLlmUsageReceipt;

/// Requête fermée pour `POST /internal/v1/worker-missions/llm-relay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerLlmRelayRequest {
    /// Identifiant de contrat (`aifm.worker-llm-relay-request.v2`).
    pub schema_version: String,
    /// UUID canonique de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Identifiant de l'étape d'exécution (`^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$`).
    #[serde(deserialize_with = "deserialize_step_id")]
    pub step_id: String,
    /// Clé d'idempotence déterministe (`^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$`).
    #[serde(deserialize_with = "deserialize_step_id")]
    pub idempotency_key: String,
    /// Indication logique de modèle demandée (`1..=128` caractères).
    #[serde(deserialize_with = "deserialize_non_blank_128")]
    pub model_hint: String,
    /// Messages de conversation (`1..=128`).
    #[serde(deserialize_with = "deserialize_llm_messages")]
    pub messages: Vec<LlmRelayMessage>,
    /// Plafond de jetons de sortie (`1..=131 072`).
    #[serde(deserialize_with = "deserialize_max_output_tokens")]
    pub max_output_tokens: u32,
    /// Drapeau explicite de souveraineté (`false` interdit tout relais externe).
    pub allow_external: bool,
}

impl WorkerLlmRelayRequest {
    /// Construit et valide une requête fermée `/llm-relay`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] ou [`BootstrapError::IntegrityViolation`]
    /// si un champ viole les bornes fermées.
    #[expect(
        clippy::too_many_arguments,
        reason = "Contrat fermé aifm.worker-llm-relay-request.v2 à 8 paramètres métier"
    )]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        step_id: String,
        idempotency_key: String,
        model_hint: String,
        messages: Vec<LlmRelayMessage>,
        max_output_tokens: u32,
        allow_external: bool,
    ) -> Result<Self, BootstrapError> {
        let req = Self {
            schema_version: String::from(SCHEMA_LLM_RELAY_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            step_id,
            idempotency_key,
            model_hint,
            messages,
            max_output_tokens,
            allow_external,
        };
        req.validate()?;
        Ok(req)
    }

    /// Valide les bornes et la taille sérialisée `<= 256 KiB` de la requête.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas de violation de schéma ou de taille.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_LLM_RELAY_REQUEST_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version llm-relay inattendu '{}' (attendu '{SCHEMA_LLM_RELAY_REQUEST_V2}')",
                    self.schema_version
                ),
            });
        }
        validate_step_identifier(&self.step_id, "step_id")?;
        validate_step_identifier(&self.idempotency_key, "idempotency_key")?;
        validate_non_blank_bounded(&self.model_hint, "model_hint", 128)?;
        if self.messages.is_empty() || self.messages.len() > MAX_LLM_MESSAGES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "messages llm-relay hors bornes ({} éléments, 1..={MAX_LLM_MESSAGES})",
                    self.messages.len()
                ),
            });
        }
        for msg in &self.messages {
            validate_llm_content(&msg.content)?;
        }
        if self.max_output_tokens == 0 || self.max_output_tokens > MAX_LLM_OUTPUT_TOKENS {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "max_output_tokens hors bornes ({}, 1..={MAX_LLM_OUTPUT_TOKENS})",
                    self.max_output_tokens
                ),
            });
        }
        let _ = encode_bounded_request_with_limit(self, MAX_LLM_RELAY_REQUEST_BYTES)?;
        Ok(())
    }
}

/// Réponse fermée retournée par `POST /internal/v1/worker-missions/llm-relay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerLlmRelayResponse {
    /// Identifiant de contrat (`aifm.worker-llm-relay-response.v2`).
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Identifiant d'étape corrélé.
    #[serde(deserialize_with = "deserialize_step_id")]
    pub step_id: String,
    /// Clé d'idempotence corrélée.
    #[serde(deserialize_with = "deserialize_step_id")]
    pub idempotency_key: String,
    /// Sortie assistant produite côté `C14` (`1..=131 072` caractères).
    #[serde(deserialize_with = "deserialize_assistant_output")]
    pub assistant_output: String,
    /// Raison de fin fermée.
    pub finish_reason: LlmFinishReason,
    /// Reçu technique d'usage `C11`.
    pub usage: WorkerLlmUsageReceipt,
}

/// Métadonnées fermées associées à un artefact structuré déposé dans `C07`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerArtifactMetadata {
    /// Type de mission productrice.
    pub mission_kind: MissionKind,
    /// Identifiant de l'étape productrice.
    #[serde(deserialize_with = "deserialize_step_id")]
    pub step_id: String,
    /// Références sources auditées (`0..=128` entrées de `1..=512` caractères).
    #[serde(deserialize_with = "deserialize_source_refs")]
    pub source_refs: Vec<String>,
}

impl WorkerArtifactMetadata {
    /// Valide les bornes des métadonnées d'artefact.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si `step_id` ou `source_refs` sortent des bornes.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        validate_step_identifier(&self.step_id, "metadata.step_id")?;
        if self.source_refs.len() > 128 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "metadata.source_refs dépasse 128 entrées ({})",
                    self.source_refs.len()
                ),
            });
        }
        for src in &self.source_refs {
            validate_non_blank_bounded(src, "metadata.source_refs[]", 512)?;
        }
        Ok(())
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/artifacts` (jusqu'à `16 MiB` utiles).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerArtifactRequest {
    /// Identifiant de contrat (`aifm.worker-artifact-request.v2`).
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID déterministe de l'artefact.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub artifact_id: String,
    /// Clé d'idempotence déterministe.
    #[serde(deserialize_with = "deserialize_step_id")]
    pub idempotency_key: String,
    /// Type MIME fermé (ex. `application/json`, `text/markdown`, `text/x-diff`).
    #[serde(deserialize_with = "deserialize_content_type")]
    pub content_type: String,
    /// Empreinte `sha256:<64hex>` des octets bruts décodés.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub sha256: String,
    /// Longueur exacte en octets bruts (`1..=16 MiB`).
    #[serde(deserialize_with = "deserialize_artifact_byte_len")]
    pub byte_len: u64,
    /// Contenu brut encodé en Base64 standard avec padding.
    pub content_base64: String,
    /// Métadonnées fermées d'origine et d'étape.
    pub metadata: WorkerArtifactMetadata,
}

impl WorkerArtifactRequest {
    /// Construit une requête `/artifacts` en calculant le SHA-256 exact sur `raw_bytes`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si `raw_bytes` est vide ou dépasse `16 MiB`,
    /// ou si un champ viole les bornes fermées.
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        artifact_id: Uuid,
        idempotency_key: String,
        content_type: String,
        raw_bytes: &[u8],
        metadata: WorkerArtifactMetadata,
    ) -> Result<Self, BootstrapError> {
        if raw_bytes.is_empty() || raw_bytes.len() > MAX_ARTIFACT_PAYLOAD_BYTES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "taille d'artefact hors bornes ({} octets, 1..={MAX_ARTIFACT_PAYLOAD_BYTES})",
                    raw_bytes.len()
                ),
            });
        }
        let byte_len =
            u64::try_from(raw_bytes.len()).map_err(|_| BootstrapError::IntegrityViolation {
                reason: String::from("taille d'artefact hors plage u64"),
            })?;
        let sha256 = prefixed_sha256(raw_bytes);
        let content_base64 = BASE64_STANDARD.encode(raw_bytes);
        let req = Self {
            schema_version: String::from(SCHEMA_ARTIFACT_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            artifact_id: artifact_id.hyphenated().to_string(),
            idempotency_key,
            content_type,
            sha256,
            byte_len,
            content_base64,
            metadata,
        };
        let _ = req.validate_and_decode_bytes()?;
        Ok(req)
    }

    /// Décode `content_base64`, vérifie `byte_len`, `sha256` et les bornes fermées.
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
        validate_step_identifier(&self.idempotency_key, "idempotency_key")?;
        validate_content_type(&self.content_type).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("content_type artefact invalide : {reason}"),
            }
        })?;
        self.metadata.validate()?;
        if self.content_base64.is_empty() || self.content_base64.len() > MAX_ARTIFACT_BASE64_BYTES {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "content_base64 artefact hors bornes ({} octets)",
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
        if u64::try_from(raw.len()).unwrap_or(u64::MAX) != self.byte_len {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "byte_len artefact divergent : déclaré {}, réel {}",
                    self.byte_len,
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
        Ok(raw)
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/artifacts/read` (réconciliation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerArtifactReadRequest {
    /// Identifiant de contrat (`aifm.worker-artifact-read.v2`).
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID de l'artefact recherché.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub artifact_id: String,
    /// Clé d'idempotence liée.
    #[serde(deserialize_with = "deserialize_step_id")]
    pub idempotency_key: String,
}

impl WorkerArtifactReadRequest {
    /// Construit une requête `/artifacts/read` fermée.
    #[must_use]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        artifact_id: Uuid,
        idempotency_key: String,
    ) -> Self {
        Self {
            schema_version: String::from(SCHEMA_ARTIFACT_READ_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            artifact_id: artifact_id.hyphenated().to_string(),
            idempotency_key,
        }
    }
}

/// Reçu durable retourné par `/artifacts` et `/artifacts/read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerArtifactReceipt {
    /// Identifiant de contrat (`aifm.worker-artifact-receipt.v2`).
    pub schema_version: String,
    /// Statut nominal attendu (`"WORKER_ARTIFACT_RECORDED"`).
    pub status: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID de l'artefact enregistré.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub artifact_id: String,
    /// Clé d'idempotence corrélée.
    #[serde(deserialize_with = "deserialize_step_id")]
    pub idempotency_key: String,
    /// Type MIME enregistré.
    #[serde(deserialize_with = "deserialize_content_type")]
    pub content_type: String,
    /// Empreinte SHA-256 enregistrée côté `C07`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub sha256: String,
    /// Longueur en octets bruts enregistrée.
    #[serde(deserialize_with = "deserialize_artifact_byte_len")]
    pub byte_len: u64,
    /// Référence de quarantaine `C07` attribuée.
    #[serde(deserialize_with = "deserialize_non_blank_id")]
    pub quarantine_ref: String,
    /// Horodatage Unix serveur en secondes (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub recorded_at: i64,
    /// Métadonnées fermées conservées.
    pub metadata: WorkerArtifactMetadata,
}

/// Statut fermé d'un jalon d'exécution publié vers `POST /internal/v1/worker-missions/events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerEventStatus {
    /// Exécution démarrée après `/claim-start`.
    Started,
    /// Étape en cours.
    Running,
    /// Suspension propre en attente d'approbation humaine (`GuardPort v1.1`).
    WaitingHumanApproval,
    /// Reprise engagée sur Pod 2.
    Resumed,
    /// Exécution terminée avec succès.
    Completed,
    /// Exécution arrêtée sur refus d'approbation humaine (`0` effet externe).
    Denied,
    /// Exécution arrêtée sur révocation (`0` effet externe).
    Revoked,
    /// Échec terminal borné.
    Failed,
}

/// Compteurs bornés inclus dans un événement jalon `/events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerEventCounters {
    /// Étapes achevées.
    pub steps_completed: u64,
    /// Nombre total d'étapes connues.
    pub steps_total: u64,
    /// Nombre d'appels LLM effectués (relais `C14` ou local).
    pub llm_calls: u64,
    /// Nombre d'artefacts déposés dans `C07`.
    pub artifacts_deposited: u64,
    /// Nombre d'appels outils exécutés.
    pub tool_calls: u64,
}

/// Requête fermée pour `POST /internal/v1/worker-missions/events` (`<= 8 KiB`, zéro secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerEventRequest {
    /// Identifiant de contrat (`aifm.worker-event-request.v2`).
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Type de mission.
    pub mission_kind: MissionKind,
    /// Numéro de séquence monotone (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_u64")]
    pub event_seq: u64,
    /// Phase d'exécution bornée (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    #[serde(deserialize_with = "deserialize_event_phase")]
    pub phase: String,
    /// Identifiant de l'étape courante.
    #[serde(deserialize_with = "deserialize_step_id")]
    pub step_id: String,
    /// Pourcentage d'avancement (`0..=100`).
    #[serde(deserialize_with = "deserialize_progress_pct")]
    pub progress_pct: u8,
    /// Statut fermé du jalon.
    pub status: WorkerEventStatus,
    /// Compteurs d'exécution bornés.
    pub counters: WorkerEventCounters,
    /// Libellé court expurgé optionnel (`1..=256`, sans secret ni payload privé brut).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl WorkerEventRequest {
    /// Construit, expurge et borne (`<= 8 KiB`) un événement jalon pour `/events`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si un secret/payload brut est détecté ou
    /// si la taille dépasse `8 KiB`.
    #[expect(
        clippy::too_many_arguments,
        reason = "Contrat fermé aifm.worker-event-request.v2"
    )]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        mission_kind: MissionKind,
        event_seq: u64,
        phase: String,
        step_id: String,
        progress_pct: u8,
        status: WorkerEventStatus,
        counters: WorkerEventCounters,
        message: Option<String>,
    ) -> Result<Self, BootstrapError> {
        let req = Self {
            schema_version: String::from(SCHEMA_EVENT_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            mission_kind,
            event_seq,
            phase,
            step_id,
            progress_pct,
            status,
            counters,
            message,
        };
        req.validate()?;
        Ok(req)
    }

    /// Valide les bornes, l'absence de secrets/données privées brutes et la limite `<= 8 KiB`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas de secret détecté ou de hors-bornes.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_EVENT_REQUEST_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version event inattendu '{}' (attendu '{SCHEMA_EVENT_REQUEST_V2}')",
                    self.schema_version
                ),
            });
        }
        if self.event_seq == 0 {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from("event_seq doit être >= 1"),
            });
        }
        validate_event_phase(&self.phase).map_err(|reason| BootstrapError::IntegrityViolation {
            reason: format!("phase event invalide : {reason}"),
        })?;
        validate_step_identifier(&self.step_id, "step_id")?;
        if self.progress_pct > 100 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!("progress_pct hors bornes ({} > 100)", self.progress_pct),
            });
        }
        if let Some(ref msg) = self.message {
            validate_scrubbed_event_text("message", msg, 256)?;
        }
        let _ = encode_bounded_request_with_limit(self, MAX_EVENT_REQUEST_BYTES)?;
        Ok(())
    }
}

/// Reçu retourné par `POST /internal/v1/worker-missions/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerEventReceipt {
    /// Identifiant de contrat (`aifm.worker-event-receipt.v2`).
    pub schema_version: String,
    /// Statut nominal (`"WORKER_EVENT_RECORDED"`).
    pub status: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Séquence confirmée.
    #[serde(deserialize_with = "deserialize_positive_u64")]
    pub event_seq: u64,
    /// Horodatage Unix serveur en secondes (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub recorded_at: i64,
}

/// Contenu structuré sérialisé dans `checkpoint_blob` avant arrêt du Pod 1 sur `require_approval`.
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
    /// Identifiant d'évaluation / demande d'approbation `GuardPort v1.1`.
    #[serde(deserialize_with = "deserialize_printable_token")]
    pub approval_request_id: String,
    /// UUID de l'action en attente d'approbation.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub action_id: String,
    /// Digest canonique `sha256:<64hex>` de l'intention d'action.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub action_intent_digest: String,
    /// Verbe d'action expurgé (ex. `connector.send_email`).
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
}

fn default_checkpoint_blob_schema() -> String {
    String::from(SCHEMA_CHECKPOINT_BLOB_V2)
}

impl SuspendedCheckpointBlob {
    /// Sérialise ce blob en JSON ASCII canonique et retourne `(blob_str, sha256)`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si la taille dépasse `1 MiB`.
    pub fn to_canonical_json_with_sha256(&self) -> Result<(String, String), BootstrapError> {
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
        let sha = prefixed_sha256(&bytes);
        let text = String::from_utf8(bytes).map_err(|err| BootstrapError::IntegrityViolation {
            reason: format!("checkpoint_blob non UTF-8 : {err}"),
        })?;
        Ok((text, sha))
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/checkpoint`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerCheckpointRequest {
    /// Identifiant de contrat (`aifm.worker-checkpoint-request.v2`).
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative Pod 1.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID de l'acquittement durable.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub acknowledgement_id: String,
    /// UUID de la réclamation `/claim-start`.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub claim_id: String,
    /// État suspendu attendu (`"WAITING_HUMAN_APPROVAL"`).
    #[serde(deserialize_with = "deserialize_waiting_approval_state")]
    pub state: String,
    /// Identifiant de demande d'approbation `GuardPort v1.1`.
    #[serde(deserialize_with = "deserialize_printable_token")]
    pub approval_request_id: String,
    /// UUID de l'action suspendue.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub action_id: String,
    /// Digest canonique `sha256:<64hex>` de l'intention d'action.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub action_intent_digest: String,
    /// Identifiant d'étape suspendue.
    #[serde(deserialize_with = "deserialize_step_id")]
    pub step_id: String,
    /// Blob sérialisé du checkpoint (`<= 1 MiB`).
    pub checkpoint_blob: String,
    /// Empreinte `sha256:<64hex>` sur les octets exacts de `checkpoint_blob`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub checkpoint_sha256: String,
}

impl WorkerCheckpointRequest {
    /// Construit et vérifie une requête `/checkpoint` fermée.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si l'empreinte `checkpoint_sha256` ou les
    /// bornes sont invalides.
    #[expect(
        clippy::too_many_arguments,
        reason = "Contrat fermé aifm.worker-checkpoint-request.v2"
    )]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        acknowledgement_id: Uuid,
        claim_id: Uuid,
        approval_request_id: String,
        action_id: Uuid,
        action_intent_digest: String,
        step_id: String,
        checkpoint_blob: String,
        checkpoint_sha256: String,
    ) -> Result<Self, BootstrapError> {
        let req = Self {
            schema_version: String::from(SCHEMA_CHECKPOINT_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            acknowledgement_id: acknowledgement_id.hyphenated().to_string(),
            claim_id: claim_id.hyphenated().to_string(),
            state: String::from(CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL),
            approval_request_id,
            action_id: action_id.hyphenated().to_string(),
            action_intent_digest,
            step_id,
            checkpoint_blob,
            checkpoint_sha256,
        };
        req.validate()?;
        Ok(req)
    }

    /// Vérifie le format, la taille et la correspondance exacte `checkpoint_sha256 == sha256(checkpoint_blob)`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas de divergence ou de hors-bornes.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_CHECKPOINT_REQUEST_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version checkpoint inattendu '{}'",
                    self.schema_version
                ),
            });
        }
        if self.state != CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!("état checkpoint inattendu '{}'", self.state),
            });
        }
        validate_printable_token(&self.approval_request_id, "approval_request_id", 256)?;
        parse_prefixed_sha256(&self.action_intent_digest).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("action_intent_digest invalide : {reason}"),
            }
        })?;
        validate_step_identifier(&self.step_id, "step_id")?;
        if self.checkpoint_blob.is_empty() || self.checkpoint_blob.len() > MAX_CHECKPOINT_BLOB_BYTES
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "checkpoint_blob hors bornes ({} octets, 1..={MAX_CHECKPOINT_BLOB_BYTES})",
                    self.checkpoint_blob.len()
                ),
            });
        }
        let computed = prefixed_sha256(self.checkpoint_blob.as_bytes());
        if computed != self.checkpoint_sha256 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "checkpoint_sha256 divergent : calculé {computed}, déclaré {}",
                    self.checkpoint_sha256
                ),
            });
        }
        let _ = encode_bounded_request_with_limit(self, MAX_CHECKPOINT_REQUEST_BYTES)?;
        Ok(())
    }
}

/// Reçu durable retourné par `POST /internal/v1/worker-missions/checkpoint`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerCheckpointReceipt {
    /// Identifiant de contrat (`aifm.worker-checkpoint-receipt.v2`).
    pub schema_version: String,
    /// Statut nominal (`"WORKER_CHECKPOINT_RECORDED"`).
    pub status: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// État persisté (`"WAITING_HUMAN_APPROVAL"`).
    #[serde(deserialize_with = "deserialize_waiting_approval_state")]
    pub state: String,
    /// Identifiant de demande d'approbation corrélé.
    #[serde(deserialize_with = "deserialize_printable_token")]
    pub approval_request_id: String,
    /// UUID de l'action.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub action_id: String,
    /// Digest d'intention d'action.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub action_intent_digest: String,
    /// Identifiant d'étape.
    #[serde(deserialize_with = "deserialize_step_id")]
    pub step_id: String,
    /// Empreinte SHA-256 confirmée du checkpoint.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub checkpoint_sha256: String,
    /// Horodatage Unix serveur en secondes (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub recorded_at: i64,
}

/// Décision humaine / de révocation retournée dans `/resume-context` (`C15` / `GuardPort v1.1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeApprovalDecision {
    /// Action approuvée par l'humain et revalidée `C04`.
    Approved,
    /// Action refusée par l'humain (`0` effet externe).
    Denied,
    /// Autorisation ou sujet révoqué avant exécution (`0` effet externe).
    Revoked,
}

impl ResumeApprovalDecision {
    /// Représentation canonique `snake_case`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Revoked => "revoked",
        }
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/resume-context` (Pod 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerResumeContextRequest {
    /// Identifiant de contrat (`aifm.worker-resume-context-request.v2`).
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la nouvelle tentative Pod 2.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID de l'acquittement durable Pod 2.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub acknowledgement_id: String,
    /// UUID de la réclamation `/claim-start` Pod 2.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub claim_id: String,
}

impl WorkerResumeContextRequest {
    /// Construit une requête `/resume-context` fermée pour Pod 2.
    #[must_use]
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        acknowledgement_id: Uuid,
        claim_id: Uuid,
    ) -> Self {
        Self {
            schema_version: String::from(SCHEMA_RESUME_CONTEXT_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            acknowledgement_id: acknowledgement_id.hyphenated().to_string(),
            claim_id: claim_id.hyphenated().to_string(),
        }
    }
}

/// Contexte vérifié de reprise + reçu d'approbation `C15`/`GuardPort v1.1` retourné par `/resume-context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerResumeContext {
    /// Identifiant de contrat (`aifm.worker-resume-context.v2`).
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative Pod 2.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Identifiant unique du reçu d'approbation `C15`.
    #[serde(deserialize_with = "deserialize_printable_token")]
    pub approval_id: String,
    /// Identifiant d'évaluation Phase 1 corrélé (`== approval_request_id`).
    #[serde(deserialize_with = "deserialize_printable_token")]
    pub previous_evaluation_id: String,
    /// Décision fermée (`approved`, `denied`, `revoked`).
    pub decision: ResumeApprovalDecision,
    /// Acteur humain / système ayant décidé.
    #[serde(deserialize_with = "deserialize_non_blank_id")]
    pub actor_id: String,
    /// Horodatage UTC de décision en millisecondes (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub decided_at_ms: i64,
    /// Empreinte canonique `sha256:<64hex>` du reçu d'approbation.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub approval_digest: String,
    /// URL HTTPS optionnelle du Tool Proxy `C15` (sans identifiants ni query/fragment).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_proxy_url: Option<String>,
    /// UUID de l'action approuvée/refusée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub action_id: String,
    /// Digest canonique `sha256:<64hex>` de l'intention d'action.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub action_intent_digest: String,
    /// Blob sérialisé du checkpoint suspendu (`<= 1 MiB`).
    pub checkpoint_blob: String,
    /// Empreinte `sha256:<64hex>` de `checkpoint_blob`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub checkpoint_sha256: String,
    /// Échéance Unix optionnelle en secondes de validité de la reprise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

impl WorkerResumeContext {
    /// Vérifie l'intégrité cryptographique complète du checkpoint et sa concordance exacte avec
    /// la décision `C15`/`GuardPort v1.1`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si `checkpoint_sha256`, `mission_id`,
    /// `action_id`, `action_intent_digest`, `previous_evaluation_id` ou `tool_proxy_url` diverge.
    pub fn validate(&self) -> Result<SuspendedCheckpointBlob, BootstrapError> {
        if self.schema_version != SCHEMA_RESUME_CONTEXT_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version resume-context inattendu '{}' (attendu '{SCHEMA_RESUME_CONTEXT_V2}')",
                    self.schema_version
                ),
            });
        }
        if let Some(exp) = self.expires_at
            && exp < 1
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from("expires_at resume-context doit être >= 1"),
            });
        }
        if let Some(ref proxy_url) = self.tool_proxy_url {
            let _ = validate_strict_https_endpoint_url(proxy_url, "tool_proxy_url")?;
        }
        if self.checkpoint_blob.is_empty() || self.checkpoint_blob.len() > MAX_CHECKPOINT_BLOB_BYTES
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "checkpoint_blob resume-context hors bornes ({} octets)",
                    self.checkpoint_blob.len()
                ),
            });
        }
        let computed = prefixed_sha256(self.checkpoint_blob.as_bytes());
        if computed != self.checkpoint_sha256 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "checkpoint_sha256 divergent : calculé {computed}, reçu {}",
                    self.checkpoint_sha256
                ),
            });
        }
        let blob: SuspendedCheckpointBlob =
            from_json_str_strict(&self.checkpoint_blob).map_err(|err| {
                BootstrapError::IntegrityViolation {
                    reason: format!("checkpoint_blob JSON invalide : {err}"),
                }
            })?;
        if blob.mission_id != self.mission_id {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "mission_id du checkpoint '{}' diverge de resume-context '{}'",
                    blob.mission_id, self.mission_id
                ),
            });
        }
        if blob.action_id != self.action_id {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "action_id du checkpoint '{}' diverge de resume-context '{}'",
                    blob.action_id, self.action_id
                ),
            });
        }
        if blob.action_intent_digest != self.action_intent_digest {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "action_intent_digest du checkpoint '{}' diverge de resume-context '{}'",
                    blob.action_intent_digest, self.action_intent_digest
                ),
            });
        }
        if blob.approval_request_id != self.previous_evaluation_id {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "previous_evaluation_id '{}' != approval_request_id du checkpoint '{}'",
                    self.previous_evaluation_id, blob.approval_request_id
                ),
            });
        }
        Ok(blob)
    }
}

/// Requête fermée émise au plus une fois par Pod 2 vers le Tool Proxy `C15` (`<= 256 KiB`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolProxyExecuteRequest {
    /// Identifiant de contrat (`aifm.tool-proxy-execute-request.v1`).
    pub schema_version: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de la tentative Pod 2.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID déterministe du dispatch unique.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub dispatch_id: String,
    /// Identifiant du reçu d'approbation `C15`.
    #[serde(deserialize_with = "deserialize_printable_token")]
    pub approval_id: String,
    /// Identifiant d'évaluation Phase 1 (`== approval_request_id`).
    #[serde(deserialize_with = "deserialize_printable_token")]
    pub previous_evaluation_id: String,
    /// Empreinte `sha256:<64hex>` du reçu d'approbation.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub approval_digest: String,
    /// UUID de l'action approuvée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub action_id: String,
    /// Digest canonique `sha256:<64hex>` de l'intention d'action.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub action_intent_digest: String,
    /// Charge utile expurgée de l'action (zéro token OAuth côté worker).
    pub payload: Value,
}

/// Réponse fermée retournée par le Tool Proxy `C15` après exécution unique.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolProxyExecuteResponse {
    /// Identifiant de contrat (`aifm.tool-proxy-execute-response.v1`).
    pub schema_version: String,
    /// Statut nominal (`"EXECUTED"`).
    pub status: String,
    /// UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID de l'action exécutée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub action_id: String,
    /// Digest canonique de l'intention exécutée.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub action_intent_digest: String,
    /// Identifiant d'approbation corrélé.
    #[serde(deserialize_with = "deserialize_printable_token")]
    pub approval_id: String,
    /// UUID de dispatch corrélé.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub dispatch_id: String,
    /// Référence distante d'exécution côté Tool Proxy `C15`.
    #[serde(deserialize_with = "deserialize_non_blank_id")]
    pub execution_ref: String,
    /// Empreinte `sha256:<64hex>` du résultat observé.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub output_digest: String,
    /// Horodatage UTC d'exécution en millisecondes (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub executed_at_ms: i64,
}

/// Décode strictement une réponse `/llm-relay`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille, le JSON ou le `schema_version` échoue.
pub fn decode_llm_relay_response_strict(
    raw_bytes: &[u8],
) -> Result<WorkerLlmRelayResponse, BootstrapError> {
    let resp: WorkerLlmRelayResponse =
        decode_strict_bounded(raw_bytes, MAX_LLM_RELAY_RESPONSE_BYTES, "llm-relay")?;
    if resp.schema_version != SCHEMA_LLM_RELAY_RESPONSE_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version llm-relay réponse inattendu '{}' (attendu '{SCHEMA_LLM_RELAY_RESPONSE_V2}')",
                resp.schema_version
            ),
        });
    }
    Ok(resp)
}

/// Décode strictement un reçu `/artifacts` ou `/artifacts/read`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le corps dépasse `64 KiB`, viole le schéma
/// ou présente un statut inattendu.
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
    if receipt.status != STATUS_WORKER_ARTIFACT_RECORDED {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "statut artifact-receipt inattendu '{}' (attendu '{STATUS_WORKER_ARTIFACT_RECORDED}')",
                receipt.status
            ),
        });
    }
    receipt.metadata.validate()?;
    Ok(receipt)
}

/// Décode strictement un reçu `/events`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] en cas de schéma ou statut invalide.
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
    if receipt.status != STATUS_WORKER_EVENT_RECORDED {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "statut event-receipt inattendu '{}' (attendu '{STATUS_WORKER_EVENT_RECORDED}')",
                receipt.status
            ),
        });
    }
    Ok(receipt)
}

/// Décode strictement un reçu `/checkpoint`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] en cas de schéma, statut ou état invalide.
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
    if receipt.status != STATUS_WORKER_CHECKPOINT_RECORDED {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "statut checkpoint-receipt inattendu '{}' (attendu '{STATUS_WORKER_CHECKPOINT_RECORDED}')",
                receipt.status
            ),
        });
    }
    Ok(receipt)
}

/// Décode strictement une réponse `/resume-context` et vérifie l'intégrité du checkpoint.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille, le JSON, le SHA-256 du blob ou
/// la corrélation `previous_evaluation_id`/`action_intent_digest` échoue.
pub fn decode_resume_context_strict(
    raw_bytes: &[u8],
) -> Result<WorkerResumeContext, BootstrapError> {
    let ctx: WorkerResumeContext =
        decode_strict_bounded(raw_bytes, MAX_RESUME_CONTEXT_BYTES, "resume-context")?;
    let _ = ctx.validate()?;
    Ok(ctx)
}

/// Décode strictement une réponse du Tool Proxy `C15`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le corps ou le statut est invalide.
pub fn decode_tool_proxy_response_strict(
    raw_bytes: &[u8],
) -> Result<ToolProxyExecuteResponse, BootstrapError> {
    let resp: ToolProxyExecuteResponse =
        decode_strict_bounded(raw_bytes, MAX_TOOL_PROXY_BYTES, "tool-proxy-response")?;
    if resp.schema_version != SCHEMA_TOOL_PROXY_EXECUTE_RESPONSE_V1 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version tool-proxy inattendu '{}' (attendu '{SCHEMA_TOOL_PROXY_EXECUTE_RESPONSE_V1}')",
                resp.schema_version
            ),
        });
    }
    if resp.status != STATUS_TOOL_PROXY_EXECUTED {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "statut tool-proxy inattendu '{}' (attendu '{STATUS_TOOL_PROXY_EXECUTED}')",
                resp.status
            ),
        });
    }
    Ok(resp)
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

/// Vérifie qu'un identifiant d'étape ou clé d'idempotence respecte `^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si le format est violé.
pub fn validate_step_identifier(raw: &str, field_name: &str) -> Result<(), BootstrapError> {
    let mut bytes = raw.bytes();
    let Some(first) = bytes.next() else {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} ne peut pas être vide"),
        });
    };
    if raw.len() > 128
        || !first.is_ascii_alphanumeric()
        || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} hors grammaire ^[A-Za-z0-9][A-Za-z0-9._:-]{{0,127}}$"),
        });
    }
    Ok(())
}

/// Vérifie qu'un texte court publié dans `/events` ne contient ni secret, ni identifiant URL,
/// ni contenu JSON/documentaire brut (`INV-052`).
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
            reason: format!("{field_name} event vide, blanc ou supérieur à {max_chars} caractères"),
        });
    }
    if raw.chars().any(char::is_control) {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} event interdit les caractères de contrôle"),
        });
    }
    if contains_url_userinfo(raw) || contains_sensitive_secret_marker(raw) {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "{field_name} event refusé : marqueur de secret ou donnée privée brute détecté"
            ),
        });
    }
    let trimmed = raw.trim();
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "{field_name} event refuse les charges JSON brutes (jalon synthétique uniquement)"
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

/// Valide un type MIME fermé `type/subtype`.
///
/// # Errors
/// Retourne une description statique si la syntaxe MIME est invalide.
pub fn validate_content_type(raw: &str) -> Result<(), &'static str> {
    let Some((major, minor)) = raw.split_once('/') else {
        return Err("type/sous-type MIME attendu");
    };
    if major.is_empty()
        || minor.is_empty()
        || major.len() > 64
        || minor.len() > 64
        || !is_mime_segment(major)
        || !is_mime_segment(minor)
    {
        return Err("segment MIME hors grammaire [a-z0-9][a-z0-9.+_-]{0,63}");
    }
    Ok(())
}

fn is_mime_segment(seg: &str) -> bool {
    let mut bytes = seg.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && bytes.all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'+' | b'_' | b'-')
        })
}

fn validate_event_phase(raw: &str) -> Result<(), &'static str> {
    if raw.len() > 64 {
        return Err("phase dépasse 64 octets");
    }
    validate_workflow_name(raw).map_err(|_| "phase hors grammaire [a-z0-9][a-z0-9._-]{0,63}")
}

fn validate_printable_token(
    raw: &str,
    field_name: &str,
    max_bytes: usize,
) -> Result<(), BootstrapError> {
    if raw.is_empty() || raw.len() > max_bytes || !raw.bytes().all(|b| matches!(b, 0x21..=0x7e)) {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} doit contenir 1..={max_bytes} octets ASCII [!-~]"),
        });
    }
    Ok(())
}

fn validate_non_blank_bounded(
    raw: &str,
    field_name: &str,
    max_chars: usize,
) -> Result<(), BootstrapError> {
    let len = raw.chars().count();
    if len == 0
        || len > max_chars
        || raw.chars().all(is_python_whitespace)
        || raw.chars().any(char::is_control)
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "{field_name} doit être non blanc sans contrôle (1..={max_chars} caractères)"
            ),
        });
    }
    Ok(())
}

fn validate_llm_content(raw: &str) -> Result<(), BootstrapError> {
    let len = raw.chars().count();
    if len == 0 || len > MAX_LLM_MESSAGE_CHARS {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "contenu message llm-relay hors bornes ({len} caractères, 1..={MAX_LLM_MESSAGE_CHARS})"
            ),
        });
    }
    Ok(())
}

fn deserialize_step_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_step_identifier(&raw, "step_id").map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_printable_token<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_printable_token(&raw, "token", 256).map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_non_blank_128<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_non_blank_bounded(&raw, "identifiant", 128).map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_llm_message_content<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_llm_content(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_llm_messages<'de, D>(deserializer: D) -> Result<Vec<LlmRelayMessage>, D::Error>
where
    D: Deserializer<'de>,
{
    let items = Vec::<LlmRelayMessage>::deserialize(deserializer)?;
    if items.is_empty() || items.len() > MAX_LLM_MESSAGES {
        return Err(de::Error::custom(format!(
            "messages doit contenir entre 1 et {MAX_LLM_MESSAGES} entrées"
        )));
    }
    Ok(items)
}

fn deserialize_max_output_tokens<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    let val = u32::deserialize(deserializer)?;
    if val == 0 || val > MAX_LLM_OUTPUT_TOKENS {
        return Err(de::Error::custom(format!(
            "max_output_tokens doit être compris entre 1 et {MAX_LLM_OUTPUT_TOKENS}"
        )));
    }
    Ok(val)
}

fn deserialize_assistant_output<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    let len = raw.chars().count();
    if len == 0 || len > 131_072 {
        return Err(de::Error::custom(
            "assistant_output doit contenir entre 1 et 131072 caractères",
        ));
    }
    Ok(raw)
}

fn deserialize_source_refs<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let refs = Vec::<String>::deserialize(deserializer)?;
    if refs.len() > 128 {
        return Err(de::Error::custom("source_refs limité à 128 entrées"));
    }
    for item in &refs {
        validate_non_blank_bounded(item, "source_refs[]", 512).map_err(de::Error::custom)?;
    }
    Ok(refs)
}

fn deserialize_content_type<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_content_type(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_artifact_byte_len<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let val = u64::deserialize(deserializer)?;
    let max_u64 = u64::try_from(MAX_ARTIFACT_PAYLOAD_BYTES).unwrap_or(u64::MAX);
    if val == 0 || val > max_u64 {
        return Err(de::Error::custom(format!(
            "byte_len doit être compris entre 1 et {MAX_ARTIFACT_PAYLOAD_BYTES}"
        )));
    }
    Ok(val)
}

fn deserialize_positive_u64<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let val = u64::deserialize(deserializer)?;
    if val == 0 {
        return Err(de::Error::custom("entier positif attendu (>= 1)"));
    }
    Ok(val)
}

fn deserialize_event_phase<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_event_phase(&raw).map_err(de::Error::custom)?;
    Ok(raw)
}

fn deserialize_progress_pct<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: Deserializer<'de>,
{
    let val = u8::deserialize(deserializer)?;
    if val > 100 {
        return Err(de::Error::custom("progress_pct doit être <= 100"));
    }
    Ok(val)
}

fn deserialize_waiting_approval_state<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    if raw != CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL {
        return Err(de::Error::custom(format!(
            "state doit valoir '{CHECKPOINT_STATE_WAITING_HUMAN_APPROVAL}'"
        )));
    }
    Ok(raw)
}

/// Construit une carte d'attributs JSON canonique pour `tool_proxy_payload` sans champ inconnu.
#[must_use]
pub fn sanitize_empty_action_payload(payload: Option<Value>) -> Value {
    payload.unwrap_or_else(|| Value::Object(serde_json::Map::new()))
}

/// Vérifie qu'un objet JSON plat ou structuré ne contient aucun champ caché interdit pour le Tool Proxy.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si un secret brut est détecté dans les clés
/// ou valeurs textuelles de `payload`.
pub fn validate_sanitized_action_payload(payload: &Value) -> Result<(), BootstrapError> {
    let mut stack = vec![(0_usize, payload)];
    while let Some((depth, node)) = stack.pop() {
        if depth > 32 {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from("profondeur action_payload excessive (> 32)"),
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
    Ok(())
}

/// Décode un éventuel code d'erreur `409` v2 (`ARTIFACT_NOT_RECORDED` / `ARTIFACT_CONFLICT`) sans
/// relâcher `decode_error_strict` sur le catalogue `aifm.worker-mission-error.v1`.
pub(crate) fn extract_v2_conflict_code(err_bytes: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct V2ConflictErrorRaw {
        schema_version: String,
        code: String,
        #[allow(dead_code)]
        retryable: bool,
    }
    let text = std::str::from_utf8(err_bytes).ok()?;
    let parsed: V2ConflictErrorRaw = from_json_str_strict(text).ok()?;
    if (parsed.schema_version == "aifm.worker-mission-error.v1"
        || parsed.schema_version == "aifm.worker-mission-error.v2")
        && (parsed.code == ERR_ARTIFACT_NOT_RECORDED || parsed.code == ERR_ARTIFACT_CONFLICT)
    {
        return Some(parsed.code);
    }
    None
}

/// Convertit une table de compteurs en `BTreeMap` pour journaux/tests sans secrets.
#[must_use]
pub fn counters_summary_map(counters: WorkerEventCounters) -> BTreeMap<&'static str, u64> {
    BTreeMap::from([
        ("steps_completed", counters.steps_completed),
        ("steps_total", counters.steps_total),
        ("llm_calls", counters.llm_calls),
        ("artifacts_deposited", counters.artifacts_deposited),
        ("tool_calls", counters.tool_calls),
    ])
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

        // v1 doit rejeter un champ v2 inconnu de v1.
        let mut bad_v1 = v1_json.clone();
        bad_v1.as_object_mut().unwrap().insert(
            String::from("mission_kind"),
            Value::String(String::from("workflow_run")),
        );
        assert!(decode_manifest_strict(bad_v1.to_string().as_bytes()).is_err());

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

        // v2 sans mission_kind -> refusé.
        let mut missing_kind = v1_json;
        missing_kind.as_object_mut().unwrap().insert(
            String::from("schema_version"),
            Value::String(String::from(SCHEMA_MANIFEST_V2)),
        );
        assert!(decode_manifest_strict(missing_kind.to_string().as_bytes()).is_err());
    }

    #[test]
    fn event_rejects_secrets_raw_json_and_oversized_payloads() {
        let m = Uuid::from_u128(0x1111);
        let a = Uuid::from_u128(0x2222);

        assert!(
            WorkerEventRequest::new(
                m,
                a,
                MissionKind::WorkflowRun,
                1,
                String::from("execution"),
                String::from("step_1"),
                50,
                WorkerEventStatus::Running,
                WorkerEventCounters::default(),
                Some(String::from("Étape validée sans secret")),
            )
            .is_ok()
        );

        for forbidden in [
            "Bearer secret-token-123",
            "sk-live-abcdef123456",
            "api_key=mysecret",
            "https://user:pass@example.com/hook",
            "-----BEGIN PRIVATE KEY-----",
            "{\"private_doc\":\"raw content\"}",
            "x\ny",
        ] {
            assert!(
                WorkerEventRequest::new(
                    m,
                    a,
                    MissionKind::WorkflowRun,
                    1,
                    String::from("execution"),
                    String::from("step_1"),
                    50,
                    WorkerEventStatus::Running,
                    WorkerEventCounters::default(),
                    Some(String::from(forbidden)),
                )
                .is_err(),
                "message sensible doit être rejeté : {forbidden}"
            );
        }

        assert!(
            WorkerEventRequest::new(
                m,
                a,
                MissionKind::WorkflowRun,
                1,
                String::from("execution"),
                String::from("step_1"),
                101,
                WorkerEventStatus::Running,
                WorkerEventCounters::default(),
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn artifact_supports_payloads_beyond_32kib_and_detects_tampered_sha() {
        let m = Uuid::from_u128(0x1111);
        let a = Uuid::from_u128(0x2222);
        let art = Uuid::from_u128(0x3333);
        let big = vec![b'A'; 96 * 1024]; // 96 KiB > 32 KiB
        let mut req = WorkerArtifactRequest::new(
            m,
            a,
            art,
            String::from("art-key-1"),
            String::from("text/markdown"),
            &big,
            WorkerArtifactMetadata {
                mission_kind: MissionKind::WebResearch,
                step_id: String::from("synthesize"),
                source_refs: vec![String::from("https://example.invalid/doc")],
            },
        )
        .unwrap();
        assert_eq!(req.validate_and_decode_bytes().unwrap().len(), 96 * 1024);

        req.sha256 = format!("sha256:{}", "0".repeat(64));
        assert!(req.validate_and_decode_bytes().is_err());
    }

    #[test]
    fn resume_context_validates_checkpoint_hash_and_evaluation_binding() {
        let m = Uuid::from_u128(0x1111);
        let a1 = Uuid::from_u128(0x2221);
        let a2 = Uuid::from_u128(0x2222);
        let action_id = Uuid::from_u128(0x4444);
        let digest = format!("sha256:{}", "c".repeat(64));

        let blob = SuspendedCheckpointBlob {
            schema_version: String::from(SCHEMA_CHECKPOINT_BLOB_V2),
            mission_id: m.hyphenated().to_string(),
            attempt_id: Some(a1.hyphenated().to_string()),
            mission_kind: Some(MissionKind::WorkflowRun),
            run_id: None,
            step_id: Some(String::from("send_mail")),
            approval_request_id: String::from("eval-req-001"),
            action_id: action_id.hyphenated().to_string(),
            action_intent_digest: digest.clone(),
            action_verb: Some(String::from("connector.send_email")),
            target_scope: Some(String::from("mail:recipient")),
            action_payload: Some(serde_json::json!({ "subject": "Rapport" })),
            local_state_cursor: None,
        };
        let (blob_str, blob_sha) = blob.to_canonical_json_with_sha256().unwrap();

        let ctx_val = serde_json::json!({
            "schema_version": SCHEMA_RESUME_CONTEXT_V2,
            "mission_id": m.hyphenated().to_string(),
            "attempt_id": a2.hyphenated().to_string(),
            "approval_id": "appr-001",
            "previous_evaluation_id": "eval-req-001",
            "decision": "approved",
            "actor_id": "user:louis",
            "decided_at_ms": 1_767_225_600_000_i64,
            "approval_digest": format!("sha256:{}", "d".repeat(64)),
            "tool_proxy_url": "https://127.0.0.1:9443/internal/v1/tool-proxy/execute",
            "action_id": action_id.hyphenated().to_string(),
            "action_intent_digest": digest,
            "checkpoint_blob": blob_str,
            "checkpoint_sha256": blob_sha,
        });
        let ctx = decode_resume_context_strict(ctx_val.to_string().as_bytes()).unwrap();
        assert_eq!(ctx.decision, ResumeApprovalDecision::Approved);

        let mut bad_eval = ctx_val.clone();
        bad_eval.as_object_mut().unwrap().insert(
            String::from("previous_evaluation_id"),
            Value::String(String::from("eval-other")),
        );
        assert!(decode_resume_context_strict(bad_eval.to_string().as_bytes()).is_err());

        let mut tampered_sha = ctx_val;
        tampered_sha.as_object_mut().unwrap().insert(
            String::from("checkpoint_sha256"),
            Value::String(format!("sha256:{}", "f".repeat(64))),
        );
        assert!(decode_resume_context_strict(tampered_sha.to_string().as_bytes()).is_err());
    }
}
