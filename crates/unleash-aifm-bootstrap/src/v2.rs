// SPDX-License-Identifier: Apache-2.0
//! Contrat wire `worker-missions.v2` et moteur déterministe de shards (`ADR-25` · `ADR-26`).
//!
//! Ce module implémente la couche opt-in côté worker Unleash pour :
//! - la typologie `mission_kind` et `execution_profile` (`per_event` / `micro_batch`) ;
//! - la validation et l'exécution bornée d'un shard d'une **seule** entreprise (`1 workflow = 1 entreprise`,
//!   `1 Pod = 1 tenant`, `max_items <= 1000` conforme à `ADR-18`/`ADR-26`) avec reprise après
//!   `last_committed_index`, isolation par item (`failed_dlq`), respect strict d'`INV-035`
//!   (`outcome_unknown` jamais réessayé automatiquement) et circuit-breaker déterministe ;
//! - les enveloppes fermées des échanges mTLS `worker-missions.v2` (`/events`, `/artifacts`,
//!   `/checkpoint`, `/resume-context`, `/batch-report`).
//!
//! Le worker ne se connecte jamais directement à `NATS JetStream` ni à `PostgreSQL` : seul
//! `AIFM C12` porte le bus durable et relaie les coordonnées de corrélation (`nats_stream_seq`).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::BootstrapError;
use crate::wire::{
    canonical_ascii_json_bytes, decode_strict_bounded, deserialize_canonical_uuid,
    deserialize_positive_i64, deserialize_prefixed_sha256, deserialize_workflow_name,
    parse_canonical_uuid, parse_prefixed_sha256, prefixed_sha256, validate_workflow_name,
};

/// Schéma d'un shard d'exécution `worker-missions.v2` (`ADR-26`).
pub const SCHEMA_BATCH_SHARD_V2: &str = "aifm.worker-batch-shard.v2";

/// Schéma d'une requête `POST /internal/v1/worker-missions/batch-report` (`ADR-26`).
pub const SCHEMA_BATCH_REPORT_REQUEST_V2: &str = "aifm.worker-batch-report-request.v2";

/// Schéma du reçu durable retourné par `/batch-report` (`ADR-26`).
pub const SCHEMA_BATCH_REPORT_RECEIPT_V2: &str = "aifm.worker-batch-report-receipt.v2";

/// Schéma d'une requête `POST /internal/v1/worker-missions/events` (`ADR-25`).
pub const SCHEMA_WORKER_EVENTS_REQUEST_V2: &str = "aifm.worker-events-request.v2";

/// Schéma du reçu retourné par `/events` (`ADR-25`).
pub const SCHEMA_WORKER_EVENTS_RECEIPT_V2: &str = "aifm.worker-events-receipt.v2";

/// Schéma d'une requête `POST /internal/v1/worker-missions/artifacts` (`ADR-25`).
pub const SCHEMA_WORKER_ARTIFACT_REQUEST_V2: &str = "aifm.worker-artifact-request.v2";

/// Schéma du reçu retourné par `/artifacts` (`ADR-25`).
pub const SCHEMA_WORKER_ARTIFACT_RECEIPT_V2: &str = "aifm.worker-artifact-receipt.v2";

/// Schéma d'une requête `POST /internal/v1/worker-missions/checkpoint` (`ADR-25`).
pub const SCHEMA_WORKER_CHECKPOINT_REQUEST_V2: &str = "aifm.worker-checkpoint-request.v2";

/// Schéma du reçu retourné par `/checkpoint` (`ADR-25`).
pub const SCHEMA_WORKER_CHECKPOINT_RECEIPT_V2: &str = "aifm.worker-checkpoint-receipt.v2";

/// Schéma d'une requête `POST /internal/v1/worker-missions/resume-context` (`ADR-25`).
pub const SCHEMA_WORKER_RESUME_CONTEXT_REQUEST_V2: &str = "aifm.worker-resume-context-request.v2";

/// Schéma du contexte signé retourné par `/resume-context` (`ADR-25`).
pub const SCHEMA_WORKER_RESUME_CONTEXT_V2: &str = "aifm.worker-resume-context.v2";

/// Plafond absolu d'items dans un shard `micro_batch` (`ADR-18` / `ADR-26`).
pub const MAX_BATCH_SHARD_ITEMS: u32 = 1_000;

/// Seuil par défaut du circuit-breaker en points de base (`2000` = `20.00 %`).
pub const DEFAULT_CIRCUIT_BREAKER_RATIO_BPS: u16 = 2_000;

/// Échantillon minimal par défaut avant ouverture du circuit-breaker.
pub const DEFAULT_CIRCUIT_BREAKER_MIN_SAMPLES: u32 = 10;

/// Longueur maximale d'un identifiant `event_id` ou `ordering_key` (`128` octets).
pub const MAX_EVENT_KEY_BYTES: usize = 128;

/// Taille maximale en octets d'une requête `/batch-report` (`2 MiB`).
pub const MAX_BATCH_REPORT_REQUEST_BYTES: usize = 2 * 1024 * 1024;

/// Taille maximale en octets d'une requête `/events` (`64 KiB`).
pub const MAX_WORKER_EVENTS_REQUEST_BYTES: usize = 65_536;

/// Taille maximale en octets d'une requête `/artifacts` (`4 MiB`).
pub const MAX_WORKER_ARTIFACT_REQUEST_BYTES: usize = 4 * 1024 * 1024;

/// Taille maximale en octets d'une requête `/checkpoint` ou réponse `/resume-context` (`512 KiB`).
pub const MAX_WORKER_CHECKPOINT_BYTES: usize = 512 * 1024;

/// Nombre maximal d'événements de progression dans un lot `/events`.
pub const MAX_WORKER_EVENTS_PER_BATCH: usize = 100;

/// Nature typée d'une mission `worker-missions.v2` (`ADR-25`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MissionKind {
    /// Exécution d'un workflow versionné `unleash.workflow.v1.2`.
    WorkflowRun,
    /// Procédure réutilisable (`F019`) en mode replay sans modèle ou supervisé.
    AutomationReplay,
    /// Diagnostic de code, tests et patch isolé (`J05`).
    CodeDiagnosticJ05,
    /// Recherche et extraction Web sous contrôle egress `AI-Guard`.
    WebResearch,
    /// Revue de commit historique (`abc@7`, `ADR-24`).
    CommitReview,
}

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

/// Résultat observé et horodaté d'un item d'un shard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchItemOutcome {
    /// Rang séquentiel de l'item dans le shard.
    pub item_index: u32,
    /// Identifiant d'événement dédupliqué.
    pub event_id: String,
    /// Clé d'ordonnancement associée si présente.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordering_key: Option<String>,
    /// Issue fermée de l'item.
    pub disposition: ItemDisposition,
    /// Horodatage UTC d'observation (secondes Unix).
    pub observed_at_unix_secs: i64,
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
    /// Dernier `item_index` ayant produit une issue exécutée (`None` si aucun).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_committed_index: Option<u32>,
    /// Détail ordonné de chaque item évalué ou ignoré.
    pub items: Vec<BatchItemOutcome>,
}

/// Requête fermée pour `POST /internal/v1/worker-missions/batch-report` (`ADR-26`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerBatchReportRequest {
    /// Version de contrat (`aifm.worker-batch-report-request.v2`).
    pub schema_version: String,
    /// Rapport détaillé du shard.
    pub report: BatchShardReport,
    /// Empreinte canonique `sha256:...` du champ `report`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub report_sha256: String,
}

impl WorkerBatchReportRequest {
    /// Construit une requête `/batch-report` avec calcul de son empreinte SHA-256 canonique.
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

/// Jalon d'exécution borné publié vers `POST /internal/v1/worker-missions/events` (`ADR-25`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerExecutionEvent {
    /// Numéro de séquence monotone dans la tentative (`>= 1`).
    pub sequence: u64,
    /// Type d'événement fermé (ex. `shard_started`, `item_completed`, `circuit_breaker_tripped`).
    pub event_type: String,
    /// État ou étape courante bornée.
    pub stage: String,
    /// Pourcentage d'avancement optionnel (`0..=100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_percent: Option<u8>,
    /// Horodatage UTC d'émission (secondes Unix).
    pub emitted_at_unix_secs: i64,
}

/// Requête fermée pour `POST /internal/v1/worker-missions/events` (`ADR-25`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerEventBatchRequest {
    /// Version de contrat (`aifm.worker-events-request.v2`).
    pub schema_version: String,
    /// Identifiant UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// Identifiant UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Lot borné d'événements sans secret ni contenu documentaire brut.
    pub events: Vec<WorkerExecutionEvent>,
}

/// Reçu retourné par `POST /internal/v1/worker-missions/events` (`ADR-25`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerEventBatchReceipt {
    /// Version de contrat (`aifm.worker-events-receipt.v2`).
    pub schema_version: String,
    /// Nombre d'événements acceptés.
    pub accepted_count: u32,
    /// Dernière séquence persistée pour la tentative.
    pub last_sequence: u64,
}

/// Requête fermée pour `POST /internal/v1/worker-missions/artifacts` (`C07`, `ADR-25`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerArtifactUploadRequest {
    /// Version de contrat (`aifm.worker-artifact-request.v2`).
    pub schema_version: String,
    /// Identifiant UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// Identifiant UUID de la tentative.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Clé d'idempotence déterministe de l'artefact.
    pub artifact_key: String,
    /// Type MIME fermé (ex. `application/json`, `text/markdown`).
    pub media_type: String,
    /// Taille exacte des octets bruts avant encodage Base64.
    pub byte_length: u64,
    /// Empreinte `sha256:...` des octets bruts.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub content_sha256: String,
    /// Contenu encodé en Base64 standard.
    pub content_base64: String,
}

/// Reçu idempotent retourné par `POST /internal/v1/worker-missions/artifacts` (`ADR-25`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerArtifactUploadReceipt {
    /// Version de contrat (`aifm.worker-artifact-receipt.v2`).
    pub schema_version: String,
    /// Référence durable `C07` attribuée à l'artefact.
    pub artifact_ref: String,
    /// Empreinte `sha256:...` vérifiée par `C07`/`C12`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub content_sha256: String,
    /// Taille vérifiée en octets.
    pub byte_length: u64,
}

/// Requête fermée pour `POST /internal/v1/worker-missions/checkpoint` (`GuardPort v1.1`, `ADR-25`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerCheckpointRequest {
    /// Version de contrat (`aifm.worker-checkpoint-request.v2`).
    pub schema_version: String,
    /// Identifiant UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// Identifiant UUID de la tentative suspendue (Pod 1).
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Identifiant de demande d'approbation `C15` / `GuardPort v1.1`.
    pub approval_request_id: String,
    /// Empreinte canonique `sha256:...` de l'action en attente d'approbation.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub action_digest_sha256: String,
    /// État sérialisé du checkpoint (sans aucun secret) encodé en Base64.
    pub checkpoint_base64: String,
    /// Empreinte `sha256:...` des octets bruts du checkpoint.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub checkpoint_sha256: String,
}

/// Reçu durable retourné par `POST /internal/v1/worker-missions/checkpoint` (`ADR-25`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerCheckpointReceipt {
    /// Version de contrat (`aifm.worker-checkpoint-receipt.v2`).
    pub schema_version: String,
    /// Identifiant UUID du checkpoint persisté.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub checkpoint_id: String,
    /// Empreinte `sha256:...` confirmée par `C12`.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub checkpoint_sha256: String,
    /// Indique que le Pod 1 peut s'arrêter proprement (`waiting_human_approval`).
    pub pod_release_authorized: bool,
}

/// Requête fermée pour `POST /internal/v1/worker-missions/resume-context` (Pod 2, `ADR-25`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerResumeContextRequest {
    /// Version de contrat (`aifm.worker-resume-context-request.v2`).
    pub schema_version: String,
    /// Identifiant UUID de la mission.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub mission_id: String,
    /// Identifiant UUID de la nouvelle tentative (Pod 2).
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub attempt_id: String,
    /// Identifiant UUID du checkpoint à recharger.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub checkpoint_id: String,
}

/// Décision humaine vérifiée attachée à un contexte de reprise (`GuardPort v1.1`, `ADR-25`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ResumeApprovalDecision {
    /// Action approuvée exactement pour `action_digest_sha256`.
    Approved,
    /// Action refusée par l'opérateur ; aucun effet externe ne doit être émis.
    Rejected,
    /// Mandat ou approbation révoquée (`C04`) ; clôture sans effet externe.
    Revoked,
}

/// Contexte vérifié retourné par `POST /internal/v1/worker-missions/resume-context` (`ADR-25`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerResumeContext {
    /// Version de contrat (`aifm.worker-resume-context.v2`).
    pub schema_version: String,
    /// Identifiant UUID du checkpoint rechargé.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub checkpoint_id: String,
    /// Identifiant de la demande d'approbation `C15` / `GuardPort v1.1`.
    pub approval_request_id: String,
    /// Décision d'approbation vérifiée.
    pub approval_decision: ResumeApprovalDecision,
    /// Empreinte canonique `sha256:...` de l'action approuvée/refusée.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub action_digest_sha256: String,
    /// État sérialisé du checkpoint encodé en Base64.
    pub checkpoint_base64: String,
    /// Empreinte `sha256:...` des octets bruts du checkpoint.
    #[serde(deserialize_with = "deserialize_prefixed_sha256")]
    pub checkpoint_sha256: String,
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
    let mut executed_samples: u32 = 0;
    let mut hard_failures: u32 = 0;
    let mut circuit_breaker_tripped = false;
    let mut last_committed_index = resume_after_index;

    for item in &spec.items {
        if let Some(resume_idx) = resume_after_index
            && item.item_index <= resume_idx
        {
            continue;
        }

        let observed_at = clock_unix_secs();
        let disposition = if circuit_breaker_tripped {
            skipped_circuit_open_count = skipped_circuit_open_count.saturating_add(1);
            ItemDisposition::SkippedCircuitOpen
        } else {
            let disp = executor(item);
            executed_samples = executed_samples.saturating_add(1);
            last_committed_index = Some(item.item_index);
            match &disp {
                ItemDisposition::Succeeded { .. } => {
                    succeeded_count = succeeded_count.saturating_add(1);
                }
                ItemDisposition::RetryableError { .. } => {
                    retryable_count = retryable_count.saturating_add(1);
                }
                ItemDisposition::FailedDlq { .. } => {
                    failed_dlq_count = failed_dlq_count.saturating_add(1);
                    hard_failures = hard_failures.saturating_add(1);
                }
                ItemDisposition::OutcomeUnknown { .. } => {
                    outcome_unknown_count = outcome_unknown_count.saturating_add(1);
                    hard_failures = hard_failures.saturating_add(1);
                }
                ItemDisposition::SkippedCircuitOpen => {
                    skipped_circuit_open_count = skipped_circuit_open_count.saturating_add(1);
                }
            }
            if executed_samples >= spec.circuit_breaker_min_samples {
                let failure_ratio_bps = u64::from(hard_failures)
                    .saturating_mul(10_000)
                    .checked_div(u64::from(executed_samples))
                    .unwrap_or(0);
                if failure_ratio_bps >= u64::from(spec.circuit_breaker_failure_ratio_bps) {
                    circuit_breaker_tripped = true;
                }
            }
            disp
        };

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
        circuit_breaker_tripped,
        last_committed_index,
        items: outcomes,
    })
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
    Ok(receipt)
}

/// Décode strictement un reçu `/events` (`ADR-25`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille, le JSON ou `schema_version` échoue.
pub fn decode_worker_events_receipt_strict(
    raw_bytes: &[u8],
) -> Result<WorkerEventBatchReceipt, BootstrapError> {
    let receipt: WorkerEventBatchReceipt =
        decode_strict_bounded(raw_bytes, crate::wire::MAX_RECEIPT_BYTES, "reçu events")?;
    if receipt.schema_version != SCHEMA_WORKER_EVENTS_RECEIPT_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version inattendue pour events : '{}'",
                receipt.schema_version
            ),
        });
    }
    Ok(receipt)
}

/// Décode strictement un reçu `/artifacts` (`ADR-25`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille, le JSON ou `schema_version` échoue.
pub fn decode_worker_artifact_receipt_strict(
    raw_bytes: &[u8],
) -> Result<WorkerArtifactUploadReceipt, BootstrapError> {
    let receipt: WorkerArtifactUploadReceipt =
        decode_strict_bounded(raw_bytes, crate::wire::MAX_RECEIPT_BYTES, "reçu artifacts")?;
    if receipt.schema_version != SCHEMA_WORKER_ARTIFACT_RECEIPT_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version inattendue pour artifacts : '{}'",
                receipt.schema_version
            ),
        });
    }
    Ok(receipt)
}

/// Décode strictement un reçu `/checkpoint` (`ADR-25`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille, le JSON ou `schema_version` échoue.
pub fn decode_worker_checkpoint_receipt_strict(
    raw_bytes: &[u8],
) -> Result<WorkerCheckpointReceipt, BootstrapError> {
    let receipt: WorkerCheckpointReceipt =
        decode_strict_bounded(raw_bytes, crate::wire::MAX_RECEIPT_BYTES, "reçu checkpoint")?;
    if receipt.schema_version != SCHEMA_WORKER_CHECKPOINT_RECEIPT_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version inattendue pour checkpoint : '{}'",
                receipt.schema_version
            ),
        });
    }
    Ok(receipt)
}

/// Décode strictement un contexte signé `/resume-context` (`ADR-25`).
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la taille, le JSON ou `schema_version` échoue.
pub fn decode_worker_resume_context_strict(
    raw_bytes: &[u8],
) -> Result<WorkerResumeContext, BootstrapError> {
    let ctx: WorkerResumeContext = decode_strict_bounded(
        raw_bytes,
        MAX_WORKER_CHECKPOINT_BYTES,
        "contexte resume-context",
    )?;
    if ctx.schema_version != SCHEMA_WORKER_RESUME_CONTEXT_V2 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version inattendue pour resume-context : '{}'",
                ctx.schema_version
            ),
        });
    }
    Ok(ctx)
}

fn validate_event_key(raw: &str, field_name: &str) -> Result<(), BootstrapError> {
    if raw.is_empty() || raw.len() > MAX_EVENT_KEY_BYTES {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "{field_name} hors bornes ({} octets, attendu 1..={MAX_EVENT_KEY_BYTES})",
                raw.len()
            ),
        });
    }
    if raw.trim() != raw || raw.chars().any(char::is_control) {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "{field_name} ne doit contenir ni espaces de bord ni caractères de contrôle"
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

        // Après 10 échantillons (min_samples=10), 2 échecs = 2000 bps (20 %) => ouverture immédiate.
        assert!(report.circuit_breaker_tripped);
        assert_eq!(report.failed_dlq_count, 2);
        assert_eq!(report.succeeded_count, 8);
        assert_eq!(report.skipped_circuit_open_count, 40);
        assert_eq!(report.last_committed_index, Some(9));
        assert!(matches!(
            report.items.get(10).map(|item| &item.disposition),
            Some(ItemDisposition::SkippedCircuitOpen)
        ));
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
}
