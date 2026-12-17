// SPDX-License-Identifier: Apache-2.0
//! Contrat wire ADR 0012 / `AIFM-033` et moteur déterministe de shards (`ADR-26`) :
//! - `POST /internal/v1/worker-missions/shard-context` (`aifm.worker-shard-context-request.v2` -> `aifm.worker-shard-context.v2`)
//! - `POST /internal/v1/worker-missions/item-commit` (`aifm.worker-item-commit-request.v2` -> `aifm.worker-item-commit-receipt.v2`)
//! - `POST /internal/v1/worker-missions/batch-report` (`aifm.worker-batch-report-request.v2` -> `aifm.worker-batch-report-receipt.v2`)
//! - Validation et exécution bornée d'un shard d'une **seule** entreprise (`1 workflow = 1 entreprise`,
//!   `1 Pod = 1 tenant`, `max_items <= 1000` conforme à `ADR-18`/`ADR-26`) avec reprise après
//!   `last_committed_index`, isolation par item (`failed_dlq`), respect strict d'`INV-035`
//!   (`outcome_unknown` jamais réessayé automatiquement) et circuit-breaker déterministe.
//!
//! Le worker ne se connecte jamais directement à `NATS JetStream` ni à `PostgreSQL` : seul
//! `AIFM C12` porte le bus durable et relaie les coordonnées de corrélation (`nats_stream_seq`).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::error::BootstrapError;
use crate::wire::{
    canonical_ascii_json_bytes, decode_strict_bounded, deserialize_canonical_uuid,
    deserialize_positive_i64, deserialize_prefixed_sha256, deserialize_workflow_name,
    encode_bounded_utf8_request_with_limit, parse_canonical_uuid, parse_prefixed_sha256,
    prefixed_sha256, validate_workflow_name,
};
use crate::wire_v2::{
    deserialize_pod_uid, require_canonical_uuid, require_non_nil_canonical_uuid, validate_pod_uid,
};

/// Schéma d'un shard d'exécution `worker-missions.v2` (`ADR-26`).
pub const SCHEMA_BATCH_SHARD_V2: &str = "aifm.worker-batch-shard.v2";

/// Schéma d'une requête `POST /internal/v1/worker-missions/shard-context` (`ADR 0012` / `AIFM-033`).
pub const SCHEMA_SHARD_CONTEXT_REQUEST_V2: &str = "aifm.worker-shard-context-request.v2";

/// Schéma d'une réponse `POST /internal/v1/worker-missions/shard-context` (`ADR 0012` / `AIFM-033`).
pub const SCHEMA_SHARD_CONTEXT_V2: &str = "aifm.worker-shard-context.v2";

/// Schéma d'une requête `POST /internal/v1/worker-missions/item-commit` (`ADR 0012` / `AIFM-033`).
pub const SCHEMA_ITEM_COMMIT_REQUEST_V2: &str = "aifm.worker-item-commit-request.v2";

/// Schéma du reçu durable retourné par `POST /internal/v1/worker-missions/item-commit` (`ADR 0012`).
pub const SCHEMA_ITEM_COMMIT_RECEIPT_V2: &str = "aifm.worker-item-commit-receipt.v2";

/// Schéma d'une requête `POST /internal/v1/worker-missions/batch-report` (`ADR-26`).
pub const SCHEMA_BATCH_REPORT_REQUEST_V2: &str = "aifm.worker-batch-report-request.v2";

/// Schéma du reçu durable retourné par `/batch-report` (`ADR-26`).
pub const SCHEMA_BATCH_REPORT_RECEIPT_V2: &str = "aifm.worker-batch-report-receipt.v2";

/// Schéma de la réponse lecture seule `GET /internal/v1/worker-missions/shards/{shard_id}/attempts/{attempt_id}/receipt` (`ASTRA-030`).
pub const SCHEMA_ATTEMPT_RECEIPT_STATUS_V2: &str = "aifm.worker-attempt-receipt-status.v2";

/// Plafond absolu d'items dans un shard `micro_batch` (`ADR-18` / `ADR-26`).
pub const MAX_BATCH_SHARD_ITEMS: u32 = 1_000;

/// Seuil par défaut du circuit-breaker en points de base (`2000` = `20.00 %`).
pub const DEFAULT_CIRCUIT_BREAKER_RATIO_BPS: u16 = 2_000;

/// Échantillon minimal par défaut avant ouverture du circuit-breaker.
pub const DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES: u32 = 10;

/// Longueur maximale d'un identifiant `event_id` ou `ordering_key` (`128` octets).
pub const MAX_EVENT_KEY_BYTES: usize = 128;

/// Taille maximale en octets d'une requête `/shard-context` (`16 KiB`).
pub const MAX_SHARD_CONTEXT_REQUEST_BYTES: usize = 16 * 1024;

/// Taille maximale en octets d'une réponse `/shard-context` (`2 MiB`).
pub const MAX_SHARD_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Taille maximale en octets d'une requête `/item-commit` (`32 KiB`).
pub const MAX_ITEM_COMMIT_REQUEST_BYTES: usize = 32 * 1024;

/// Taille maximale en octets d'une requête `/batch-report` (`2 MiB`).
pub const MAX_BATCH_REPORT_REQUEST_BYTES: usize = 2 * 1024 * 1024;

/// Taille maximale en octets d'une réponse `GET .../attempts/{attempt_id}/receipt` (`64 KiB`, `ASTRA-030`).
pub const MAX_BATCH_REPORT_READ_RESPONSE_BYTES: usize = 64 * 1024;

/// Nature typée d'une mission `worker-missions.v2` (`ADR-25`), réexportée depuis [`crate::wire`].
pub use crate::wire::MissionKind;

/// Profil d'exécution événementielle d'un shard `worker-missions.v2` (`ADR-26`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ExecutionProfile {
    /// Exactement un événement par Pod isolé (workflows lourds, agentiques, approbations).
    PerEvent,
    /// Lot homogène d'une seule entreprise (`1..=1000` items) exécuté séquentiellement dans un Pod.
    MicroBatch,
}

/// Métadonnées de déclenchement événementiel corrélées au bus durable `NATS JetStream` (`ADR-26`).
///
/// Le champ `nats_stream_seq` est purement informatif pour l'audit et la corrélation ; le worker
/// Unleash ne se connecte jamais directement à NATS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventTriggerMetadata {
    /// Identifiant unique de l'événement dans le scope `(tenant_id, workflow_id, event_id)`.
    pub event_id: String,
    /// Clé d'ordonnancement optionnelle (les événements de même clé sont sérialisés par le contrôle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordering_key: Option<String>,
    /// Horodatage UTC d'ingestion en millisecondes Unix.
    pub ingested_at_unix_ms: i64,
    /// Séquence optionnelle du flux `NATS JetStream` à titre de corrélation d'audit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nats_stream_seq: Option<u64>,
}

/// Item individuel d'un shard `per_event` ou `micro_batch` (`ADR-26`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchShardItem {
    /// Rang séquentiel `0..len` dans le shard.
    pub item_index: u32,
    /// Métadonnées de déclenchement et déduplication de cet événement.
    pub trigger: EventTriggerMetadata,
    /// Empreinte canonique `sha256:...` attendue de `payload`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub payload_sha256: String,
    /// Données métier JSON de l'événement (sans aucun secret fournisseur ni jeton OAuth).
    pub payload: Value,
}

/// Spécification fermée d'un shard attribué à un Pod worker (`ADR-26`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchShardSpec {
    /// Version de contrat (`aifm.worker-batch-shard.v2`).
    pub schema_version: String,
    /// Identifiant UUID canonique du shard.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub shard_id: String,
    /// Identifiant UUID canonique de l'entreprise propriétaire (étanchéité `1 Pod = 1 tenant`).
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub tenant_id: String,
    /// Identifiant logique du workflow (appartient exclusivement à `tenant_id`).
    #[serde(deserialize_with = "deserialize_workflow_name")]
    pub workflow: String,
    /// Révision immuable résolue au dispatch (`INV-018`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub workflow_revision: i64,
    /// Nature de la mission.
    pub mission_kind: MissionKind,
    /// Profil d'exécution (`per_event` ou `micro_batch`).
    pub execution_profile: ExecutionProfile,
    /// Borne maximale autorisée d'items (`1..=1000`).
    pub max_items: u32,
    /// Seuil d'ouverture du circuit-breaker en points de base (`1..=10000`, défaut `2000` = 20 %).
    pub circuit_breaker_failure_ratio_bps: u16,
    /// Nombre minimal d'items traités avant évaluation du circuit-breaker (`>= 1`).
    pub circuit_breaker_min_samples: u32,
    /// Liste ordonnée des items du shard.
    pub items: Vec<BatchShardItem>,
}

impl BatchShardSpec {
    /// Valide intégralement la cohérence, l'étanchéité et les empreintes du shard avant exécution.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si une borne, une empreinte, l'unicité des
    /// `event_id` ou la règle de cardinalité `per_event` / `micro_batch` est violée.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_BATCH_SHARD_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version de shard inattendue '{}' (attendu '{SCHEMA_BATCH_SHARD_V2}')",
                    self.schema_version
                ),
            });
        }
        parse_canonical_uuid(&self.shard_id).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("shard_id invalide : {reason}"),
            }
        })?;
        parse_canonical_uuid(&self.tenant_id).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("tenant_id invalide : {reason}"),
            }
        })?;
        validate_workflow_name(&self.workflow).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("workflow invalide : {reason}"),
            }
        })?;
        if self.workflow_revision < 1 {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from("workflow_revision doit être >= 1"),
            });
        }
        if self.max_items == 0 || self.max_items > MAX_BATCH_SHARD_ITEMS {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "max_items hors bornes ({}, attendu 1..={MAX_BATCH_SHARD_ITEMS})",
                    self.max_items
                ),
            });
        }
        if self.circuit_breaker_failure_ratio_bps == 0
            || self.circuit_breaker_failure_ratio_bps > 10_000
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "circuit_breaker_failure_ratio_bps hors bornes ({}, attendu 1..=10000)",
                    self.circuit_breaker_failure_ratio_bps
                ),
            });
        }
        if self.circuit_breaker_min_samples == 0 {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from("circuit_breaker_min_samples doit être >= 1"),
            });
        }
        if self.items.is_empty() {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from("un shard ne peut pas être vide"),
            });
        }
        let item_count =
            u32::try_from(self.items.len()).map_err(|_| BootstrapError::IntegrityViolation {
                reason: String::from("nombre d'items du shard dépasse u32"),
            })?;
        if item_count > self.max_items {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "nombre d'items du shard ({item_count}) supérieur à max_items ({})",
                    self.max_items
                ),
            });
        }
        if self.execution_profile == ExecutionProfile::PerEvent && item_count != 1 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "execution_profile=per_event exige exactement 1 item, reçu {item_count}"
                ),
            });
        }

        self.validate_items()
    }

    fn validate_items(&self) -> Result<(), BootstrapError> {
        let mut seen_events = BTreeSet::new();
        for (pos, item) in self.items.iter().enumerate() {
            let expected_index =
                u32::try_from(pos).map_err(|_| BootstrapError::IntegrityViolation {
                    reason: String::from("index d'item hors u32"),
                })?;
            if item.item_index != expected_index {
                return Err(BootstrapError::IntegrityViolation {
                    reason: format!(
                        "item_index non séquentiel : attendu {expected_index}, reçu {}",
                        item.item_index
                    ),
                });
            }
            validate_event_key(&item.trigger.event_id, "event_id")?;
            if let Some(ref key) = item.trigger.ordering_key {
                validate_event_key(key, "ordering_key")?;
            }
            if item.trigger.ingested_at_unix_ms < 0 {
                return Err(BootstrapError::IntegrityViolation {
                    reason: format!(
                        "ingested_at_unix_ms négatif pour l'item {}",
                        item.item_index
                    ),
                });
            }
            if item.trigger.nats_stream_seq == Some(0) {
                return Err(BootstrapError::IntegrityViolation {
                    reason: format!(
                        "nats_stream_seq doit être >= 1 pour l'item {}",
                        item.item_index
                    ),
                });
            }
            if !seen_events.insert(item.trigger.event_id.as_str()) {
                return Err(BootstrapError::IntegrityViolation {
                    reason: format!(
                        "event_id dupliqué dans le shard : '{}'",
                        item.trigger.event_id
                    ),
                });
            }
            parse_prefixed_sha256(&item.payload_sha256).map_err(|reason| {
                BootstrapError::IntegrityViolation {
                    reason: format!("payload_sha256 invalide (item {expected_index}) : {reason}"),
                }
            })?;
            let canonical_payload = canonical_ascii_json_bytes(&item.payload)?;
            let actual_digest = prefixed_sha256(&canonical_payload);
            if actual_digest != item.payload_sha256 {
                return Err(BootstrapError::IntegrityViolation {
                    reason: format!(
                        "divergence payload_sha256 sur item {expected_index} : attendu {}, observé {actual_digest}",
                        item.payload_sha256
                    ),
                });
            }
        }
        Ok(())
    }
}

/// Issue fermée d'un item individuel d'un shard (`ADR-26`, `INV-035`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ItemDisposition {
    /// Item traité avec succès et empreinte de sortie vérifiée.
    Succeeded {
        /// Empreinte `sha256:...` du résultat produit.
        #[serde(deserialize_with = "deserialize_prefixed_sha256")]
        result_sha256: String,
    },
    /// Erreur transitoire pure sans effet externe engagé, éligible au backoff borné.
    RetryableError {
        /// Code d'erreur borné (sans secret).
        error_code: String,
        /// Délai conseillé en secondes avant nouvelle tentative.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_secs: Option<u64>,
    },
    /// Poison pill ou erreur terminale isolée dans la DLQ sans bloquer les autres items.
    FailedDlq {
        /// Code d'erreur borné.
        error_code: String,
        /// Motif expurgé.
        reason: String,
    },
    /// Effet externe d'issue incertaine (`INV-035`) : jamais réessayé aveuglément.
    OutcomeUnknown {
        /// Identifiant de l'action externe incertaine.
        action_id: String,
        /// Référence de réconciliation pour résolution explicite.
        reconciliation_ref: String,
    },
    /// Item non exécuté suite à l'ouverture du circuit-breaker ; restitué à la file pour reprise.
    SkippedCircuitOpen,
}

impl ItemDisposition {
    /// Vérifie qu'une disposition est un résultat d'exécution fourni au worker.
    ///
    /// # Errors
    /// Le coupe-circuit est seul habilité à produire `skipped_circuit_open`.
    pub fn validate_executor_outcome(&self) -> Result<(), BootstrapError> {
        if matches!(self, Self::SkippedCircuitOpen) {
            return Err(BootstrapError::IntegrityViolation {
                reason: "skipped_circuit_open est réservé au coupe-circuit du worker".to_owned(),
            });
        }
        Ok(())
    }
}

/// Résultat observé et horodaté d'un item d'un shard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchItemOutcome {
    /// Rang séquentiel de l'item dans le shard (`0..=999`).
    pub item_index: u32,
    /// Identifiant d'événement dédupliqué.
    pub event_id: String,
    /// Clé d'ordonnancement associée si présente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordering_key: Option<String>,
    /// Issue fermée de l'item.
    pub disposition: ItemDisposition,
    /// Horodatage UTC d'observation (secondes Unix, `>= 0`).
    pub observed_at_unix_secs: i64,
}

impl BatchItemOutcome {
    /// Valide les bornes `OpenAPI` v2 d'une issue d'item avant envoi sur `/item-commit` ou `/batch-report`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si un champ sort des bornes.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.item_index >= MAX_BATCH_SHARD_ITEMS {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!("item_index hors bornes ({} >= 1000)", self.item_index),
            });
        }
        validate_event_key(&self.event_id, "item.event_id")?;
        if let Some(ref key) = self.ordering_key {
            validate_event_key(key, "item.ordering_key")?;
        }
        if self.observed_at_unix_secs < 0 {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from("item.observed_at_unix_secs doit être >= 0"),
            });
        }
        match &self.disposition {
            ItemDisposition::Succeeded { result_sha256 } => {
                parse_prefixed_sha256(result_sha256).map_err(|reason| {
                    BootstrapError::IntegrityViolation {
                        reason: format!("disposition.result_sha256 invalide : {reason}"),
                    }
                })?;
            }
            ItemDisposition::RetryableError {
                error_code,
                retry_after_secs,
            } => {
                validate_bounded_clean_str(error_code, 64, "disposition.error_code")?;
                if let Some(secs) = retry_after_secs
                    && *secs > 86_400
                {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: String::from("disposition.retry_after_secs dépasse 86400"),
                    });
                }
            }
            ItemDisposition::FailedDlq { error_code, reason } => {
                validate_bounded_clean_str(error_code, 64, "disposition.error_code")?;
                validate_bounded_clean_str(reason, 256, "disposition.reason")?;
            }
            ItemDisposition::OutcomeUnknown {
                action_id,
                reconciliation_ref,
            } => {
                validate_bounded_clean_str(action_id, 128, "disposition.action_id")?;
                validate_bounded_clean_str(
                    reconciliation_ref,
                    128,
                    "disposition.reconciliation_ref",
                )?;
            }
            ItemDisposition::SkippedCircuitOpen => {}
        }
        Ok(())
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/shard-context` (`ADR 0012` / `AIFM-033`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerShardContextRequest {
    /// Version de contrat (`aifm.worker-shard-context-request.v2`).
    pub schema_version: String,
    /// UUID canonique de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// UUID canonique du shard.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub shard_id: String,
    /// Identifiant `pod_uid` du Pod worker (`^[A-Za-z0-9._:-]{8,128}$`).
    #[serde(deserialize_with = "deserialize_pod_uid")]
    pub pod_uid: String,
}

impl WorkerShardContextRequest {
    /// Construit et valide une requête fermée `/shard-context`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si `pod_uid` est invalide.
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        shard_id: Uuid,
        pod_uid: String,
    ) -> Result<Self, BootstrapError> {
        let req = Self {
            schema_version: String::from(SCHEMA_SHARD_CONTEXT_REQUEST_V2),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            shard_id: shard_id.hyphenated().to_string(),
            pod_uid,
        };
        req.validate()?;
        Ok(req)
    }

    /// Valide les bornes `OpenAPI` v2 de la requête `/shard-context`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas de violation.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_SHARD_CONTEXT_REQUEST_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version shard-context requête inattendue '{}'",
                    self.schema_version
                ),
            });
        }
        require_canonical_uuid(&self.mission_id, "mission_id")?;
        require_canonical_uuid(&self.attempt_id, "attempt_id")?;
        require_canonical_uuid(&self.shard_id, "shard_id")?;
        validate_pod_uid(&self.pod_uid, "pod_uid")?;
        let _ = encode_bounded_utf8_request_with_limit(self, MAX_SHARD_CONTEXT_REQUEST_BYTES)?;
        Ok(())
    }
}

/// État durable du coupe-circuit ADR-26 retourné par C12 pour relève inter-Pods (`HYP-UNL-014`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShardCircuitBreakerResumeState {
    /// Dernier `item_index` inclus dans cet état (aligné sur `resume_after_index`).
    pub last_committed_index: u32,
    /// Nombre d'items réellement exécutés (hors `SkippedCircuitOpen`).
    pub executed_samples: u32,
    /// Nombre d'échecs durs comptabilisés dans la fenêtre du coupe-circuit.
    pub hard_failures: u32,
    /// Indique si le coupe-circuit était déjà ouvert avant la perte du Pod.
    pub tripped: bool,
}

/// Réponse fermée retournée par `POST /internal/v1/worker-missions/shard-context` (`ADR 0012`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerShardContextResponse {
    /// Version de contrat (`aifm.worker-shard-context.v2`).
    pub schema_version: String,
    /// UUID de corrélation retourné par C12.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub correlation_id: String,
    /// Spécification du shard alignée 1:1 sur [`BatchShardSpec`].
    pub shard: BatchShardSpec,
    /// Dernier `item_index` déjà commité avant reprise (`None` si aucun).
    #[serde(deserialize_with = "Option::deserialize")]
    pub resume_after_index: Option<u32>,
    /// État durable optionnel du coupe-circuit ADR-26 fourni par C12 pour relève sans fichier local (`HYP-UNL-014`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_breaker_state: Option<ShardCircuitBreakerResumeState>,
}

/// Requête fermée pour `POST /internal/v1/worker-missions/item-commit` (`ADR 0012` / `AIFM-033`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerItemCommitRequest {
    /// Version de contrat (`aifm.worker-item-commit-request.v2`).
    pub schema_version: String,
    /// UUID canonique du shard.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub shard_id: String,
    /// UUID canonique de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Identifiant `pod_uid` du Pod worker (`^[A-Za-z0-9._:-]{8,128}$`).
    #[serde(deserialize_with = "deserialize_pod_uid")]
    pub pod_uid: String,
    /// Issue de l'item à persister immédiatement pré-crash.
    pub item: BatchItemOutcome,
}

impl WorkerItemCommitRequest {
    /// Construit et valide une requête fermée `/item-commit`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si `pod_uid` ou `item` est invalide.
    pub fn new(
        mission_id: Uuid,
        attempt_id: Uuid,
        shard_id: Uuid,
        pod_uid: String,
        item: BatchItemOutcome,
    ) -> Result<Self, BootstrapError> {
        let req = Self {
            schema_version: String::from(SCHEMA_ITEM_COMMIT_REQUEST_V2),
            shard_id: shard_id.hyphenated().to_string(),
            mission_id: mission_id.hyphenated().to_string(),
            attempt_id: attempt_id.hyphenated().to_string(),
            pod_uid,
            item,
        };
        req.validate()?;
        Ok(req)
    }

    /// Valide les bornes `OpenAPI` v2 de la requête `/item-commit` (`<= 32 KiB`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas de violation.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_ITEM_COMMIT_REQUEST_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version item-commit requête inattendue '{}'",
                    self.schema_version
                ),
            });
        }
        require_canonical_uuid(&self.shard_id, "shard_id")?;
        require_canonical_uuid(&self.mission_id, "mission_id")?;
        require_canonical_uuid(&self.attempt_id, "attempt_id")?;
        validate_pod_uid(&self.pod_uid, "pod_uid")?;
        self.item.validate()?;
        let _ = encode_bounded_utf8_request_with_limit(self, MAX_ITEM_COMMIT_REQUEST_BYTES)?;
        Ok(())
    }
}

/// Reçu durable retourné par `POST /internal/v1/worker-missions/item-commit` (`ADR 0012`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerItemCommitReceipt {
    /// Version de contrat (`aifm.worker-item-commit-receipt.v2`).
    pub schema_version: String,
    /// UUID de corrélation retourné par C12.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub correlation_id: String,
    /// UUID du shard acquitté.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub shard_id: String,
    /// Index de l'item acquitté (`0..=999`).
    pub item_index: u32,
    /// Dernier `item_index` commité monotone côté C12 (`0..=999`).
    pub last_committed_index: u32,
}

/// Rapport fermé d'exécution d'un shard `per_event` ou `micro_batch` (`ADR-26`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchShardReport {
    /// Identifiant UUID du shard.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub shard_id: String,
    /// Identifiant UUID de la mission AIFM.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// Identifiant UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Identifiant UUID de l'entreprise propriétaire.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub tenant_id: String,
    /// Nom du workflow exécuté.
    #[serde(deserialize_with = "deserialize_workflow_name")]
    pub workflow: String,
    /// Révision immuable engagée pour ce shard.
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub workflow_revision: i64,
    /// Nombre d'items en `succeeded`.
    pub succeeded_count: u32,
    /// Nombre d'items en `retryable_error`.
    pub retryable_count: u32,
    /// Nombre d'items isolés en `failed_dlq`.
    pub failed_dlq_count: u32,
    /// Nombre d'items en `outcome_unknown` (`INV-035`).
    pub outcome_unknown_count: u32,
    /// Nombre d'items non exécutés (`skipped_circuit_open`).
    pub skipped_circuit_open_count: u32,
    /// Indique si le circuit-breaker s'est ouvert pendant le shard.
    pub circuit_breaker_tripped: bool,
    /// Dernier index acquitté, y compris les dispositions `skipped_circuit_open`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_committed_index: Option<u32>,
    /// Détail ordonné de chaque item évalué ou ignoré.
    pub items: Vec<BatchItemOutcome>,
}

impl BatchShardReport {
    fn validate_coverage(&self) -> Result<(), BootstrapError> {
        let mut next = self.items.first().map_or(0, |item| item.item_index);
        let mut counts = [0_u32; 5];
        for item in &self.items {
            item.validate()?;
            if item.item_index != next {
                return Err(BootstrapError::IntegrityViolation {
                    reason: "suite d’index de rapport discontinue".into(),
                });
            }
            next += 1;
            match item.disposition {
                ItemDisposition::Succeeded { .. } => counts[0] += 1,
                ItemDisposition::RetryableError { .. } => counts[1] += 1,
                ItemDisposition::FailedDlq { .. } => counts[2] += 1,
                ItemDisposition::OutcomeUnknown { .. } => counts[3] += 1,
                ItemDisposition::SkippedCircuitOpen => counts[4] += 1,
            }
        }
        if self
            .items
            .last()
            .is_some_and(|item| Some(item.item_index) != self.last_committed_index)
            || counts
                != [
                    self.succeeded_count,
                    self.retryable_count,
                    self.failed_dlq_count,
                    self.outcome_unknown_count,
                    self.skipped_circuit_open_count,
                ]
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: "curseur ou compteurs incohérents avec les dispositions du rapport".into(),
            });
        }
        Ok(())
    }
}

/// Requête fermée pour `POST /internal/v1/worker-missions/batch-report` (`ADR-26`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerBatchReportRequest {
    /// Version de contrat (`aifm.worker-batch-report-request.v2`).
    pub schema_version: String,
    /// Rapport détaillé du shard.
    pub report: BatchShardReport,
    /// Empreinte canonique ASCII `sha256:...` du champ `report`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub report_sha256: String,
}

impl WorkerBatchReportRequest {
    /// Construit une requête `/batch-report` avec calcul de son empreinte SHA-256 canonique ASCII.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si la canonisation JSON échoue.
    pub fn from_report(report: BatchShardReport) -> Result<Self, BootstrapError> {
        let report_value =
            serde_json::to_value(&report).map_err(|err| BootstrapError::IntegrityViolation {
                reason: format!("sérialisation BatchShardReport échouée : {err}"),
            })?;
        let canonical = canonical_ascii_json_bytes(&report_value)?;
        let report_sha256 = prefixed_sha256(&canonical);
        Ok(Self {
            schema_version: String::from(SCHEMA_BATCH_REPORT_REQUEST_V2),
            report,
            report_sha256,
        })
    }

    /// Valide les bornes `OpenAPI` v2 et la concordance cryptographique `report_sha256` avant envoi.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] en cas de divergence ou dépassement de borne.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_BATCH_REPORT_REQUEST_V2 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version batch-report requête inattendue '{}' (attendu '{SCHEMA_BATCH_REPORT_REQUEST_V2}')",
                    self.schema_version
                ),
            });
        }
        require_canonical_uuid(&self.report.shard_id, "report.shard_id")?;
        require_canonical_uuid(&self.report.mission_id, "report.mission_id")?;
        require_canonical_uuid(&self.report.attempt_id, "report.attempt_id")?;
        require_canonical_uuid(&self.report.tenant_id, "report.tenant_id")?;
        validate_workflow_name(&self.report.workflow).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("report.workflow invalide : {reason}"),
            }
        })?;
        if self.report.workflow_revision < 1 {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from("report.workflow_revision doit être >= 1"),
            });
        }
        if self.report.items.len() > MAX_BATCH_SHARD_ITEMS as usize {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "report.items dépasse {MAX_BATCH_SHARD_ITEMS} ({})",
                    self.report.items.len()
                ),
            });
        }
        self.report.validate_coverage()?;
        if let Some(last_idx) = self.report.last_committed_index
            && last_idx >= MAX_BATCH_SHARD_ITEMS
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "report.last_committed_index hors bornes ({last_idx} >= {MAX_BATCH_SHARD_ITEMS})"
                ),
            });
        }
        parse_prefixed_sha256(&self.report_sha256).map_err(|reason| {
            BootstrapError::IntegrityViolation {
                reason: format!("report_sha256 invalide : {reason}"),
            }
        })?;
        let report_value = serde_json::to_value(&self.report).map_err(|err| {
            BootstrapError::IntegrityViolation {
                reason: format!("sérialisation BatchShardReport échouée : {err}"),
            }
        })?;
        let expected_sha256 = prefixed_sha256(&canonical_ascii_json_bytes(&report_value)?);
        if expected_sha256 != self.report_sha256 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "report_sha256 divergent : calculé {expected_sha256}, déclaré {}",
                    self.report_sha256
                ),
            });
        }
        Ok(())
    }
}

/// Reçu durable retourné par `POST /internal/v1/worker-missions/batch-report` (`ADR-26`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerBatchReportReceipt {
    /// Version de contrat (`aifm.worker-batch-report-receipt.v2`).
    pub schema_version: String,
    /// Identifiant du shard acquitté.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub shard_id: String,
    /// Empreinte `sha256:...` du rapport enregistré par `C12`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub report_sha256: String,
    /// Indique si la file `(tenant_id, workflow)` a été mise en pause par le circuit-breaker.
    pub queue_paused: bool,
    /// Nombre d'items routés vers la DLQ par `C12`.
    pub dlq_routed_count: u32,
    /// Nombre d'items remis en file (retryable ou `skipped_circuit_open`).
    pub requeued_count: u32,
    /// Horodatage UTC d'enregistrement (secondes Unix).
    pub recorded_at_unix_secs: i64,
}

/// Statut de réconciliation lecture seule retourné par C12 `GET .../shards/{shard_id}/attempts/{attempt_id}/receipt` (`ASTRA-030`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WorkerAttemptReceiptStatus {
    /// Clôture terminale confirmée (`attempt_state == "COMPLETED"` + reçu et empreinte valides).
    ConfirmedCompleted,
    /// Tentative active ou absente : jamais conclure à l'absence d'effets de bord.
    PendingReconciliation,
    /// Ligne `COMPLETED` mais reçu ou empreinte durable incohérent côté C12.
    ReceiptInconsistent,
    /// Tentative clôturée hors succès (`EXPIRED_FENCED`) sans reçu terminal.
    AttemptNotCompleted,
}

/// Réponse lecture seule de `GET /internal/v1/worker-missions/shards/{shard_id}/attempts/{attempt_id}/receipt` (`ASTRA-030`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerAttemptReceiptStatusResponse {
    /// Version de contrat (`aifm.worker-attempt-receipt-status.v2`).
    pub schema_version: String,
    /// UUID de corrélation retourné par `C12`.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub correlation_id: String,
    /// Statut de réconciliation projeté par `C12`.
    pub status: WorkerAttemptReceiptStatus,
    /// UUID canonique du tenant.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub tenant_id: String,
    /// UUID canonique de la mission d'origine.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// UUID canonique du shard d'origine.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub shard_id: String,
    /// UUID canonique de la tentative d'origine (jamais substituée par `current_attempt_id`).
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// État brut de la tentative dans `orchestration.trigger_shard_attempts` (`COMPLETED`, `ACTIVE`, `EXPIRED_FENCED`, ou `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_state: Option<String>,
    /// Indique si l'obligation d'audit C20 a été acquittée.
    #[serde(default)]
    pub c20_audit_acked: bool,
    /// Empreinte `sha256:...` du rapport clôturé (obligatoire uniquement si `status == ConfirmedCompleted`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_sha256: Option<String>,
    /// Reçu terminal durable (obligatoire uniquement si `status == ConfirmedCompleted`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<WorkerBatchReportReceipt>,
}

/// État cumulé du coupe-circuit ADR-26 conservé entre une passe initiale et une reprise de shard.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchCircuitBreakerState {
    /// Nombre total d'items exécutés sur ce shard (avant et après reprise).
    pub executed_samples: u32,
    /// Nombre cumulé d'échecs durs (`FailedDlq` + `OutcomeUnknown`).
    pub hard_failures: u32,
    /// Indique si le coupe-circuit est déjà ouvert.
    pub tripped: bool,
}

impl BatchCircuitBreakerState {
    /// Évalue si les compteurs cumulés atteignent le seuil du coupe-circuit du shard.
    #[must_use]
    pub fn is_open_for(&self, spec: &BatchShardSpec) -> bool {
        if self.tripped {
            return true;
        }
        if self.executed_samples >= spec.circuit_breaker_min_samples {
            let failure_ratio_bps = u64::from(self.hard_failures)
                .saturating_mul(10_000)
                .checked_div(u64::from(self.executed_samples))
                .unwrap_or(0);
            return failure_ratio_bps >= u64::from(spec.circuit_breaker_failure_ratio_bps);
        }
        false
    }

    /// Comptabilise une disposition exécutée et met à jour l'état du coupe-circuit.
    pub fn record_executed(&mut self, disp: &ItemDisposition, spec: &BatchShardSpec) {
        if matches!(disp, ItemDisposition::SkippedCircuitOpen) {
            return;
        }
        self.executed_samples = self.executed_samples.saturating_add(1);
        if matches!(
            disp,
            ItemDisposition::FailedDlq { .. } | ItemDisposition::OutcomeUnknown { .. }
        ) {
            self.hard_failures = self.hard_failures.saturating_add(1);
        }
        if self.is_open_for(spec) {
            self.tripped = true;
        }
    }
}

/// Exécute de façon déterministe un shard validé `per_event` ou `micro_batch` (`ADR-26`).
///
/// - Valide intégralement le shard avant toute exécution ([`BatchShardSpec::validate`]).
/// - Ignore strictement tout item d'index `<= resume_after_index` pour garantir la non-réexécution
///   des items déjà commités après crash Pod (`at-most-once`).
/// - Isole chaque item : un [`ItemDisposition::FailedDlq`] ou [`ItemDisposition::OutcomeUnknown`]
///   n'interrompt pas les suivants tant que le circuit-breaker reste fermé.
/// - Respecte strictement `INV-035` : aucun [`ItemDisposition::OutcomeUnknown`] n'est converti en
///   succès ou en retry.
/// - Déclenche le circuit-breaker dès que `executed_samples >= spec.circuit_breaker_min_samples`
///   et `(failed_dlq + outcome_unknown) * 10_000 / executed_samples >= spec.circuit_breaker_failure_ratio_bps`,
///   marquant alors tous les items restants en [`ItemDisposition::SkippedCircuitOpen`].
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si `spec`, `mission_id`, `attempt_id` ou
/// `resume_after_index` est invalide.
pub fn execute_batch_shard<F, C>(
    spec: &BatchShardSpec,
    mission_id: &str,
    attempt_id: &str,
    resume_after_index: Option<u32>,
    executor: F,
    clock_unix_secs: C,
) -> Result<BatchShardReport, BootstrapError>
where
    F: FnMut(&BatchShardItem) -> ItemDisposition,
    C: Fn() -> i64,
{
    let mut cb_state = BatchCircuitBreakerState::default();
    execute_batch_shard_with_state(
        spec,
        mission_id,
        attempt_id,
        resume_after_index,
        &mut cb_state,
        executor,
        clock_unix_secs,
    )
}

/// Variante de [`execute_batch_shard`] conservant et mettant à jour l'état cumulé
/// [`BatchCircuitBreakerState`] à travers les reprises sur `resume_after_index`.
///
/// # Errors
/// Identiques à [`execute_batch_shard`].
pub fn execute_batch_shard_with_state<F, C>(
    spec: &BatchShardSpec,
    mission_id: &str,
    attempt_id: &str,
    resume_after_index: Option<u32>,
    cb_state: &mut BatchCircuitBreakerState,
    mut executor: F,
    clock_unix_secs: C,
) -> Result<BatchShardReport, BootstrapError>
where
    F: FnMut(&BatchShardItem) -> ItemDisposition,
    C: Fn() -> i64,
{
    spec.validate()?;
    parse_canonical_uuid(mission_id).map_err(|reason| BootstrapError::IntegrityViolation {
        reason: format!("mission_id invalide : {reason}"),
    })?;
    parse_canonical_uuid(attempt_id).map_err(|reason| BootstrapError::IntegrityViolation {
        reason: format!("attempt_id invalide : {reason}"),
    })?;

    let total_items =
        u32::try_from(spec.items.len()).map_err(|_| BootstrapError::IntegrityViolation {
            reason: String::from("taille de shard hors u32"),
        })?;
    if let Some(resume_idx) = resume_after_index
        && resume_idx >= total_items
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "resume_after_index ({resume_idx}) hors bornes pour un shard de {total_items} item(s)"
            ),
        });
    }

    let mut outcomes = Vec::with_capacity(spec.items.len());
    let mut succeeded_count: u32 = 0;
    let mut retryable_count: u32 = 0;
    let mut failed_dlq_count: u32 = 0;
    let mut outcome_unknown_count: u32 = 0;
    let mut skipped_circuit_open_count: u32 = 0;
    if cb_state.is_open_for(spec) {
        cb_state.tripped = true;
    }
    let mut last_committed_index = resume_after_index;

    for item in &spec.items {
        if let Some(resume_idx) = resume_after_index
            && item.item_index <= resume_idx
        {
            continue;
        }

        let observed_at = clock_unix_secs();
        let disposition = if cb_state.tripped {
            skipped_circuit_open_count = skipped_circuit_open_count.saturating_add(1);
            ItemDisposition::SkippedCircuitOpen
        } else {
            let disp = executor(item);
            disp.validate_executor_outcome()?;
            match &disp {
                ItemDisposition::Succeeded { .. } => {
                    succeeded_count = succeeded_count.saturating_add(1);
                }
                ItemDisposition::RetryableError { .. } => {
                    retryable_count = retryable_count.saturating_add(1);
                }
                ItemDisposition::FailedDlq { .. } => {
                    failed_dlq_count = failed_dlq_count.saturating_add(1);
                }
                ItemDisposition::OutcomeUnknown { .. } => {
                    outcome_unknown_count = outcome_unknown_count.saturating_add(1);
                }
                ItemDisposition::SkippedCircuitOpen => {}
            }
            cb_state.record_executed(&disp, spec);
            disp
        };

        last_committed_index = Some(item.item_index);
        outcomes.push(BatchItemOutcome {
            item_index: item.item_index,
            event_id: item.trigger.event_id.clone(),
            ordering_key: item.trigger.ordering_key.clone(),
            disposition,
            observed_at_unix_secs: observed_at,
        });
    }

    Ok(BatchShardReport {
        shard_id: spec.shard_id.clone(),
        mission_id: mission_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        tenant_id: spec.tenant_id.clone(),
        workflow: spec.workflow.clone(),
        workflow_revision: spec.workflow_revision,
        succeeded_count,
        retryable_count,
        failed_dlq_count,
        outcome_unknown_count,
        skipped_circuit_open_count,
        circuit_breaker_tripped: cb_state.tripped,
        last_committed_index,
        items: outcomes,
    })
}

/// Décode strictement une réponse `/shard-context` (`ADR 0012` / `AIFM-033`) et valide le shard.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille, le schéma, le shard ou
/// `resume_after_index` viole le contrat.
pub fn decode_shard_context_strict(
    raw_bytes: &[u8],
) -> Result<WorkerShardContextResponse, BootstrapError> {
    let resp: WorkerShardContextResponse =
        decode_strict_bounded(raw_bytes, MAX_SHARD_RESPONSE_BYTES, "réponse shard-context")?;
    if resp.schema_version != SCHEMA_SHARD_CONTEXT_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version inattendue pour shard-context : '{}'",
                resp.schema_version
            ),
        });
    }
    let _ = require_non_nil_canonical_uuid(&resp.correlation_id, "correlation_id")?;
    resp.shard.validate()?;
    let total_items =
        u32::try_from(resp.shard.items.len()).map_err(|_| BootstrapError::IntegrityViolation {
            reason: String::from("taille de shard hors u32"),
        })?;
    if let Some(idx) = resp.resume_after_index
        && idx >= total_items
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("resume_after_index hors bornes ({idx} >= {total_items})"),
        });
    }
    Ok(resp)
}

/// Décode strictement un reçu `/item-commit` (`ADR 0012` / `AIFM-033`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille, le schéma ou les bornes échouent.
pub fn decode_item_commit_receipt_strict(
    raw_bytes: &[u8],
) -> Result<WorkerItemCommitReceipt, BootstrapError> {
    let receipt: WorkerItemCommitReceipt = decode_strict_bounded(
        raw_bytes,
        crate::wire::MAX_RECEIPT_BYTES,
        "reçu item-commit",
    )?;
    if receipt.schema_version != SCHEMA_ITEM_COMMIT_RECEIPT_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version inattendue pour item-commit : '{}'",
                receipt.schema_version
            ),
        });
    }
    let _ = require_non_nil_canonical_uuid(&receipt.correlation_id, "correlation_id")?;
    if receipt.item_index >= MAX_BATCH_SHARD_ITEMS
        || receipt.last_committed_index >= MAX_BATCH_SHARD_ITEMS
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("item_index ou last_committed_index hors bornes (>= 1000)"),
        });
    }
    Ok(receipt)
}

/// Décode strictement un reçu `/batch-report` (`ADR-26`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille, le JSON ou `schema_version` échoue.
pub fn decode_batch_report_receipt_strict(
    raw_bytes: &[u8],
) -> Result<WorkerBatchReportReceipt, BootstrapError> {
    let receipt: WorkerBatchReportReceipt = decode_strict_bounded(
        raw_bytes,
        crate::wire::MAX_RECEIPT_BYTES,
        "reçu batch-report",
    )?;
    if receipt.schema_version != SCHEMA_BATCH_REPORT_RECEIPT_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version inattendue pour batch-report : '{}'",
                receipt.schema_version
            ),
        });
    }
    if receipt.dlq_routed_count > MAX_BATCH_SHARD_ITEMS
        || receipt.requeued_count > MAX_BATCH_SHARD_ITEMS
        || receipt.recorded_at_unix_secs < 0
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "compteurs ou horodatage du reçu /batch-report hors bornes OpenAPI v2",
            ),
        });
    }
    Ok(receipt)
}

/// Décode strictement une réponse `GET .../attempts/{attempt_id}/receipt` (`ASTRA-030`) et
/// contrôle la concordance entre `status`, `attempt_state`, `report_sha256` et `receipt`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille (`> 64 KiB`), le schéma, le statut
/// ou le reçu est incohérent (par exemple `CONFIRMED_COMPLETED` sans `attempt_state == "COMPLETED"`
/// ni reçu concordant, ou reçu attaché à une tentative non confirmée).
pub fn decode_attempt_receipt_status_response_strict(
    raw_bytes: &[u8],
) -> Result<WorkerAttemptReceiptStatusResponse, BootstrapError> {
    let resp: WorkerAttemptReceiptStatusResponse = decode_strict_bounded(
        raw_bytes,
        MAX_BATCH_REPORT_READ_RESPONSE_BYTES,
        "réponse attempt-receipt-status",
    )?;
    if resp.schema_version != SCHEMA_ATTEMPT_RECEIPT_STATUS_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version inattendue pour attempt-receipt-status : '{}'",
                resp.schema_version
            ),
        });
    }
    let _ = require_non_nil_canonical_uuid(&resp.correlation_id, "correlation_id")?;
    require_canonical_uuid(&resp.tenant_id, "tenant_id")?;
    require_canonical_uuid(&resp.mission_id, "mission_id")?;
    require_canonical_uuid(&resp.shard_id, "shard_id")?;
    require_canonical_uuid(&resp.attempt_id, "attempt_id")?;
    if let Some(ref sha) = resp.report_sha256 {
        parse_prefixed_sha256(sha).map_err(|reason| BootstrapError::IntegrityViolation {
            reason: format!("report_sha256 invalide dans attempt-receipt-status : {reason}"),
        })?;
    }
    match resp.status {
        WorkerAttemptReceiptStatus::ConfirmedCompleted => {
            if resp.attempt_state.as_deref() != Some("COMPLETED") {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "attempt-receipt-status CONFIRMED_COMPLETED sans attempt_state='COMPLETED'",
                    ),
                });
            }
            let Some(ref sha) = resp.report_sha256 else {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "attempt-receipt-status CONFIRMED_COMPLETED sans report_sha256 durable",
                    ),
                });
            };
            let Some(ref rcpt) = resp.receipt else {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "attempt-receipt-status CONFIRMED_COMPLETED sans reçu terminal",
                    ),
                });
            };
            if rcpt.schema_version != SCHEMA_BATCH_REPORT_RECEIPT_V2
                || rcpt.shard_id != resp.shard_id
                || rcpt.report_sha256 != *sha
                || rcpt.dlq_routed_count > MAX_BATCH_SHARD_ITEMS
                || rcpt.requeued_count > MAX_BATCH_SHARD_ITEMS
                || rcpt.recorded_at_unix_secs < 0
            {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "reçu attempt-receipt-status incohérent avec (shard_id, report_sha256) ou hors bornes",
                    ),
                });
            }
        }
        WorkerAttemptReceiptStatus::PendingReconciliation
        | WorkerAttemptReceiptStatus::ReceiptInconsistent
        | WorkerAttemptReceiptStatus::AttemptNotCompleted => {
            if resp.receipt.is_some() {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "reçu terminal interdit pour une tentative non CONFIRMED_COMPLETED",
                    ),
                });
            }
        }
    }
    Ok(resp)
}

fn validate_event_key(raw: &str, field_name: &str) -> Result<(), BootstrapError> {
    if raw.is_empty()
        || raw.len() > MAX_EVENT_KEY_BYTES
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!("{field_name} hors grammaire ^[A-Za-z0-9._-]{{1,128}}$"),
        });
    }
    Ok(())
}

fn validate_bounded_clean_str(
    raw: &str,
    max_len: usize,
    field_name: &str,
) -> Result<(), BootstrapError> {
    if raw.is_empty()
        || raw.chars().count() > max_len
        || raw
            .chars()
            .any(|ch| (ch as u32) < 0x20 || (ch as u32) == 0x7f)
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "{field_name} hors bornes (1..={max_len}) ou contient un caractère de contrôle"
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const TEST_SHARD_ID: &str = "11111111-1111-4111-8111-111111111111";
    const TEST_TENANT_ID: &str = "22222222-2222-4222-8222-222222222222";
    const TEST_MISSION_ID: &str = "33333333-3333-4333-8333-333333333333";
    const TEST_ATTEMPT_ID: &str = "44444444-4444-4444-8444-444444444444";
    const TEST_CORR_ID: &str = "55555555-5555-4555-8555-555555555555";

    fn make_item(idx: u32, event_id: &str, ordering_key: Option<&str>) -> BatchShardItem {
        let payload = json!({ "event_index": idx, "kind": "event_c" });
        let canonical = canonical_ascii_json_bytes(&payload).expect("json canonique");
        BatchShardItem {
            item_index: idx,
            trigger: EventTriggerMetadata {
                event_id: event_id.to_owned(),
                ordering_key: ordering_key.map(str::to_owned),
                ingested_at_unix_ms: 1_796_590_000_000 + i64::from(idx),
                nats_stream_seq: Some(u64::from(idx) + 1),
            },
            payload_sha256: prefixed_sha256(&canonical),
            payload,
        }
    }

    fn make_micro_batch_spec(count: u32) -> BatchShardSpec {
        let items = (0..count)
            .map(|i| make_item(i, &format!("evt-{i:05}"), Some(&format!("acct-{}", i % 10))))
            .collect();
        BatchShardSpec {
            schema_version: String::from(SCHEMA_BATCH_SHARD_V2),
            shard_id: String::from(TEST_SHARD_ID),
            tenant_id: String::from(TEST_TENANT_ID),
            workflow: String::from("workflow-a"),
            workflow_revision: 1,
            mission_kind: MissionKind::AutomationReplay,
            execution_profile: ExecutionProfile::MicroBatch,
            max_items: MAX_BATCH_SHARD_ITEMS,
            circuit_breaker_failure_ratio_bps: DEFAULT_CIRCUIT_BREAKER_RATIO_BPS,
            circuit_breaker_min_samples: DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES,
            items,
        }
    }

    #[test]
    fn adr26_m37_report_matches_covered_suffix_and_counters() {
        let run = |cursor| {
            execute_batch_shard(
                &make_micro_batch_spec(3),
                TEST_MISSION_ID,
                TEST_ATTEMPT_ID,
                cursor,
                |_| ItemDisposition::Succeeded {
                    result_sha256: prefixed_sha256(b"result"),
                },
                || 1_796_590_300,
            )
            .unwrap()
        };
        let validate = |report| {
            WorkerBatchReportRequest::from_report(report)
                .unwrap()
                .validate()
        };
        assert!(make_micro_batch_spec(0).validate().is_err());
        for (cursor, size) in [(None, 3), (Some(0), 2), (Some(1), 1), (Some(2), 0)] {
            let report = run(cursor);
            assert_eq!(report.items.len(), size);
            assert_eq!(report.last_committed_index, Some(2));
            validate(report).unwrap();
        }
        let mut wrong = run(None);
        wrong.succeeded_count -= 1;
        wrong.retryable_count += 1;
        assert!(validate(wrong).is_err());
        let mut duplicate = run(Some(0));
        duplicate.items.last_mut().unwrap().item_index = 1;
        assert!(validate(duplicate).is_err());
        let mut gap = run(None);
        gap.items.remove(1);
        gap.succeeded_count -= 1;
        assert!(validate(gap).is_err());
        let mut behind = run(Some(1));
        behind.last_committed_index = Some(1);
        assert!(validate(behind).is_err());
    }

    #[test]
    fn adr26_per_event_profile_rejects_multiple_items() {
        let mut spec = make_micro_batch_spec(2);
        spec.execution_profile = ExecutionProfile::PerEvent;
        let err = spec.validate().expect_err("per_event doit refuser 2 items");
        assert!(matches!(err, BootstrapError::IntegrityViolation { .. }));
    }

    #[test]
    fn adr26_shard_rejects_duplicate_event_id_and_tampered_payload() {
        let mut dup_spec = make_micro_batch_spec(2);
        let first_event = dup_spec
            .items
            .first()
            .expect("item 0")
            .trigger
            .event_id
            .clone();
        dup_spec.items.get_mut(1).expect("item 1").trigger.event_id = first_event;
        assert!(matches!(
            dup_spec.validate(),
            Err(BootstrapError::IntegrityViolation { .. })
        ));

        let mut tampered = make_micro_batch_spec(1);
        tampered.items.first_mut().expect("item 0").payload = json!({ "tampered": true });
        assert!(matches!(
            tampered.validate(),
            Err(BootstrapError::IntegrityViolation { .. })
        ));
    }

    #[test]
    fn adr26_micro_batch_isolates_poison_pill_and_outcome_unknown_without_blocking_lot() {
        let spec = make_micro_batch_spec(500);
        let ok_digest = prefixed_sha256(b"ok");
        let report = execute_batch_shard(
            &spec,
            TEST_MISSION_ID,
            TEST_ATTEMPT_ID,
            None,
            |item| match item.item_index {
                42 => ItemDisposition::FailedDlq {
                    error_code: String::from("POISON_PAYLOAD"),
                    reason: String::from("champ métier invalide"),
                },
                77 => ItemDisposition::OutcomeUnknown {
                    action_id: String::from("act-77"),
                    reconciliation_ref: String::from("rec-77"),
                },
                120 => ItemDisposition::RetryableError {
                    error_code: String::from("UPSTREAM_503"),
                    retry_after_secs: Some(5),
                },
                _ => ItemDisposition::Succeeded {
                    result_sha256: ok_digest.clone(),
                },
            },
            || 1_796_590_100,
        )
        .expect("exécution shard 500 items");

        assert!(!report.circuit_breaker_tripped);
        assert_eq!(report.succeeded_count, 497);
        assert_eq!(report.failed_dlq_count, 1);
        assert_eq!(report.outcome_unknown_count, 1);
        assert_eq!(report.retryable_count, 1);
        assert_eq!(report.skipped_circuit_open_count, 0);
        assert_eq!(report.last_committed_index, Some(499));
        assert_eq!(report.items.len(), 500);

        let req = WorkerBatchReportRequest::from_report(report).expect("requête batch-report");
        assert_eq!(req.schema_version, SCHEMA_BATCH_REPORT_REQUEST_V2);
        assert!(req.report_sha256.starts_with("sha256:"));
    }

    #[test]
    fn astra_026_only_the_breaker_can_skip_an_item() {
        let mut spec = make_micro_batch_spec(2);
        spec.circuit_breaker_min_samples = 1;
        let mut breaker = BatchCircuitBreakerState::default();
        let run = |breaker: &mut BatchCircuitBreakerState, disposition: ItemDisposition| {
            execute_batch_shard_with_state(
                &spec,
                TEST_MISSION_ID,
                TEST_ATTEMPT_ID,
                None,
                breaker,
                |_| disposition.clone(),
                || 1_796_590_301,
            )
        };

        let result = run(&mut breaker, ItemDisposition::SkippedCircuitOpen);
        assert!(matches!(
            result,
            Err(BootstrapError::IntegrityViolation { .. })
        ));
        assert_eq!(breaker, BatchCircuitBreakerState::default());

        let report = run(
            &mut breaker,
            ItemDisposition::FailedDlq {
                error_code: "STOP".to_owned(),
                reason: "synthetic failure".to_owned(),
            },
        )
        .unwrap();
        assert!(report.circuit_breaker_tripped);
        assert_eq!(report.failed_dlq_count, 1);
        assert_eq!(report.skipped_circuit_open_count, 1);
        assert_eq!(breaker.executed_samples, 1);
    }

    #[test]
    fn adr26_circuit_breaker_trips_at_20_percent_and_skips_remaining_items_for_hotfix() {
        let spec = make_micro_batch_spec(50);
        let ok_digest = prefixed_sha256(b"ok");
        let report = execute_batch_shard(
            &spec,
            TEST_MISSION_ID,
            TEST_ATTEMPT_ID,
            None,
            |item| {
                if item.item_index < 2 {
                    ItemDisposition::FailedDlq {
                        error_code: String::from("WF_BUG"),
                        reason: String::from("erreur systématique v1"),
                    }
                } else {
                    ItemDisposition::Succeeded {
                        result_sha256: ok_digest.clone(),
                    }
                }
            },
            || 1_796_590_200,
        )
        .expect("exécution avec circuit-breaker");

        assert!(report.circuit_breaker_tripped);
        assert_eq!(report.failed_dlq_count, 2);
        assert_eq!(report.succeeded_count, 8);
        assert_eq!(report.skipped_circuit_open_count, 40);
        // C12 enregistre aussi les dispositions skipped_circuit_open.
        assert_eq!(report.last_committed_index, Some(49));
        WorkerBatchReportRequest::from_report(report.clone())
            .unwrap()
            .validate()
            .unwrap();
        assert!(matches!(
            report.items.get(10).map(|item| &item.disposition),
            Some(ItemDisposition::SkippedCircuitOpen)
        ));
    }

    #[test]
    fn adr26_m16_reopened_breaker_matches_uninterrupted_shard() {
        let dir = unleash_testkit::local_test_dir("cb-resume").unwrap();
        let path = dir.path().join("cb.json");
        let spec = make_micro_batch_spec(15);
        let execute = |item: &BatchShardItem| match item.item_index {
            0 | 9 => ItemDisposition::FailedDlq {
                error_code: "WF_BUG".into(),
                reason: "invalid row".into(),
            },
            _ => ItemDisposition::Succeeded {
                result_sha256: prefixed_sha256(b"ok"),
            },
        };
        let run = |cursor, state: &mut BatchCircuitBreakerState| {
            execute_batch_shard_with_state(
                &spec,
                TEST_MISSION_ID,
                TEST_ATTEMPT_ID,
                cursor,
                state,
                execute,
                || 1_796_590_301,
            )
            .unwrap()
        };
        let mut final_state = BatchCircuitBreakerState::default();
        let full = run(None, &mut final_state);
        assert_eq!(full.skipped_circuit_open_count, 5);
        let mut prefix = BatchCircuitBreakerState::default();
        for (index, item) in full.items.iter().take(10).enumerate() {
            prefix.record_executed(&item.disposition, &spec);
            crate::journal::save_private_json_state(&path, &prefix, "test ADR-26").unwrap();
            let raw = crate::journal::read_verified_private_state_file(&path)
                .unwrap()
                .unwrap();
            let mut restored = serde_json::from_str(&raw).unwrap();
            let resumed = run(Some(item.item_index), &mut restored);
            assert_eq!(
                resumed.items,
                full.items.get(index + 1..).unwrap(),
                "after {index}"
            );
            assert_eq!(restored, final_state);
        }
    }

    #[test]
    fn adr26_crash_resume_never_reexecutes_previously_committed_items() {
        let spec = make_micro_batch_spec(20);
        let ok_digest = prefixed_sha256(b"ok");
        let mut executed_indices = Vec::new();
        let report = execute_batch_shard(
            &spec,
            TEST_MISSION_ID,
            TEST_ATTEMPT_ID,
            Some(9),
            |item| {
                executed_indices.push(item.item_index);
                ItemDisposition::Succeeded {
                    result_sha256: ok_digest.clone(),
                }
            },
            || 1_796_590_300,
        )
        .expect("reprise après index 9");

        assert_eq!(executed_indices, (10..20).collect::<Vec<_>>());
        assert_eq!(report.succeeded_count, 10);
        assert_eq!(report.items.len(), 10);
        assert_eq!(report.last_committed_index, Some(19));
    }

    #[test]
    fn adr26_m16_resume_is_bounded_by_actual_shard() {
        for idx in [1, 2, 999] {
            let bytes=serde_json::to_vec(&json!({"schema_version":SCHEMA_SHARD_CONTEXT_V2,
                "correlation_id":TEST_CORR_ID,"shard":make_micro_batch_spec(2),"resume_after_index":idx})).unwrap();
            assert_eq!(
                decode_shard_context_strict(&bytes).is_ok(),
                idx == 1,
                "{idx}"
            );
        }
    }

    #[test]
    fn adr26_m16_missing_cursor_is_not_an_explicit_fresh_start() {
        let mut response = json!({
            "schema_version": SCHEMA_SHARD_CONTEXT_V2, "correlation_id": TEST_CORR_ID,
            "shard": make_micro_batch_spec(2), "resume_after_index": null
        });
        let decode =
            |value: &Value| decode_shard_context_strict(&serde_json::to_vec(value).unwrap());
        assert_eq!(decode(&response).unwrap().resume_after_index, None);
        response
            .as_object_mut()
            .unwrap()
            .remove("resume_after_index");
        assert!(matches!(
            decode(&response),
            Err(BootstrapError::IntegrityViolation { .. })
        ));
    }

    #[test]
    fn adr0012_shard_context_and_item_commit_roundtrip_and_strict_decode() {
        let shard = make_micro_batch_spec(2);
        let sc_resp_bytes = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_SHARD_CONTEXT_V2,
            "correlation_id": TEST_CORR_ID,
            "shard": shard,
            "resume_after_index": 0
        }))
        .expect("serialize shard-context");
        let sc = decode_shard_context_strict(&sc_resp_bytes).expect("decode shard-context");
        assert_eq!(sc.resume_after_index, Some(0));
        assert_eq!(sc.shard.items.len(), 2);

        let ic_bytes = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_ITEM_COMMIT_RECEIPT_V2,
            "correlation_id": TEST_CORR_ID,
            "shard_id": TEST_SHARD_ID,
            "item_index": 1,
            "last_committed_index": 1
        }))
        .expect("serialize item-commit");
        let ic = decode_item_commit_receipt_strict(&ic_bytes).expect("decode item-commit");
        assert_eq!(ic.last_committed_index, 1);

        // Nil correlation_id must be rejected fail-closed on both ADR 0012 decoders.
        let nil_shard_ctx = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_SHARD_CONTEXT_V2,
            "correlation_id": "00000000-0000-0000-0000-000000000000",
            "shard": shard,
            "resume_after_index": null
        }))
        .expect("serialize nil shard-context");
        assert!(matches!(
            decode_shard_context_strict(&nil_shard_ctx),
            Err(BootstrapError::IntegrityViolation { .. })
        ));

        let nil_item_commit = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_ITEM_COMMIT_RECEIPT_V2,
            "correlation_id": "00000000-0000-0000-0000-000000000000",
            "shard_id": TEST_SHARD_ID,
            "item_index": 0,
            "last_committed_index": 0
        }))
        .expect("serialize nil item-commit");
        assert!(matches!(
            decode_item_commit_receipt_strict(&nil_item_commit),
            Err(BootstrapError::IntegrityViolation { .. })
        ));

        // OpenAPI bounds on WorkerBatchReportReceipt (dlq/requeued <= 1000, recorded_at >= 0).
        let bad_br_dlq = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_BATCH_REPORT_RECEIPT_V2,
            "shard_id": TEST_SHARD_ID,
            "report_sha256": prefixed_sha256(b"r"),
            "queue_paused": false,
            "dlq_routed_count": 1001,
            "requeued_count": 0,
            "recorded_at_unix_secs": 1_796_600_000
        }))
        .expect("serialize bad br dlq");
        assert!(matches!(
            decode_batch_report_receipt_strict(&bad_br_dlq),
            Err(BootstrapError::IntegrityViolation { .. })
        ));

        let bad_br_ts = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_BATCH_REPORT_RECEIPT_V2,
            "shard_id": TEST_SHARD_ID,
            "report_sha256": prefixed_sha256(b"r"),
            "queue_paused": false,
            "dlq_routed_count": 0,
            "requeued_count": 0,
            "recorded_at_unix_secs": -1
        }))
        .expect("serialize bad br ts");
        assert!(matches!(
            decode_batch_report_receipt_strict(&bad_br_ts),
            Err(BootstrapError::IntegrityViolation { .. })
        ));
    }

    #[test]
    fn t_astra_030_attempt_receipt_status_strict_decode() {
        let sha = prefixed_sha256(b"report-body");
        let corr = "11111111-1111-4111-8111-111111111111";
        let mission = "22222222-2222-4222-8222-222222222222";
        let attempt = "33333333-3333-4333-8333-333333333333";

        let valid = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_ATTEMPT_RECEIPT_STATUS_V2,
            "correlation_id": corr,
            "status": "CONFIRMED_COMPLETED",
            "tenant_id": TEST_TENANT_ID,
            "mission_id": mission,
            "shard_id": TEST_SHARD_ID,
            "attempt_id": attempt,
            "attempt_state": "COMPLETED",
            "c20_audit_acked": true,
            "report_sha256": sha,
            "receipt": {
                "schema_version": SCHEMA_BATCH_REPORT_RECEIPT_V2,
                "shard_id": TEST_SHARD_ID,
                "report_sha256": sha,
                "queue_paused": false,
                "dlq_routed_count": 0,
                "requeued_count": 0,
                "recorded_at_unix_secs": 1_796_600_000
            }
        }))
        .expect("serialize valid attempt receipt status");
        let parsed = decode_attempt_receipt_status_response_strict(&valid).expect("decode valid");
        assert_eq!(
            parsed.status,
            WorkerAttemptReceiptStatus::ConfirmedCompleted
        );
        assert!(parsed.c20_audit_acked);

        // CONFIRMED_COMPLETED with non-COMPLETED attempt_state must fail closed.
        let bad_state = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_ATTEMPT_RECEIPT_STATUS_V2,
            "correlation_id": corr,
            "status": "CONFIRMED_COMPLETED",
            "tenant_id": TEST_TENANT_ID,
            "mission_id": mission,
            "shard_id": TEST_SHARD_ID,
            "attempt_id": attempt,
            "attempt_state": "ACTIVE",
            "c20_audit_acked": false,
            "report_sha256": sha,
            "receipt": {
                "schema_version": SCHEMA_BATCH_REPORT_RECEIPT_V2,
                "shard_id": TEST_SHARD_ID,
                "report_sha256": sha,
                "queue_paused": false,
                "dlq_routed_count": 0,
                "requeued_count": 0,
                "recorded_at_unix_secs": 1_796_600_000
            }
        }))
        .expect("serialize bad state");
        assert!(matches!(
            decode_attempt_receipt_status_response_strict(&bad_state),
            Err(BootstrapError::IntegrityViolation { .. })
        ));

        // Non-CONFIRMED_COMPLETED carrying a receipt must fail closed.
        let forged_rcpt = serde_json::to_vec(&json!({
            "schema_version": SCHEMA_ATTEMPT_RECEIPT_STATUS_V2,
            "correlation_id": corr,
            "status": "ATTEMPT_NOT_COMPLETED",
            "tenant_id": TEST_TENANT_ID,
            "mission_id": mission,
            "shard_id": TEST_SHARD_ID,
            "attempt_id": attempt,
            "attempt_state": "EXPIRED_FENCED",
            "c20_audit_acked": false,
            "receipt": {
                "schema_version": SCHEMA_BATCH_REPORT_RECEIPT_V2,
                "shard_id": TEST_SHARD_ID,
                "report_sha256": sha,
                "queue_paused": false,
                "dlq_routed_count": 0,
                "requeued_count": 0,
                "recorded_at_unix_secs": 1_796_600_000
            }
        }))
        .expect("serialize forged receipt");
        assert!(matches!(
            decode_attempt_receipt_status_response_strict(&forged_rcpt),
            Err(BootstrapError::IntegrityViolation { .. })
        ));

        // Oversized (> 64 KiB) payload must fail closed.
        let huge = vec![b' '; MAX_BATCH_REPORT_READ_RESPONSE_BYTES + 1];
        assert!(matches!(
            decode_attempt_receipt_status_response_strict(&huge),
            Err(BootstrapError::IntegrityViolation { .. })
        ));
    }
}
