// SPDX-License-Identifier: Apache-2.0
//! Structures wire fermées et validation cryptographique du protocole AIFM C12 (`ADR-24`).

use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use unleash_domain::Sha256Digest;
use unleash_protocol::from_json_str_strict;
use uuid::Uuid;

use crate::error::BootstrapError;

/// Version de schéma de la requête `/internal/v1/worker-missions/fetch`.
pub const SCHEMA_MISSION_REQUEST_V1: &str = "aifm.worker-mission-request.v1";

/// Version de schéma de la réponse manifeste de `/fetch`.
pub const SCHEMA_MANIFEST_V1: &str = "aifm.worker-mission.v1";

/// Version de schéma de la requête `/internal/v1/worker-missions/acknowledge`.
pub const SCHEMA_ACK_REQUEST_V1: &str = "aifm.worker-acknowledgement-request.v1";

/// Version de schéma de la requête `/internal/v1/worker-missions/acknowledgement`.
pub const SCHEMA_ACK_READ_REQUEST_V1: &str = "aifm.worker-acknowledgement-read.v1";

/// Version de schéma du reçu durable retourné par `/acknowledge` et `/acknowledgement`.
pub const SCHEMA_ACK_RECEIPT_V1: &str = "aifm.worker-acknowledgement.v1";

/// Version de schéma des erreurs structurées AIFM C12.
pub const SCHEMA_ERROR_V1: &str = "aifm.worker-mission-error.v1";

/// Statut nominal du reçu durable AIFM confirmant l'enregistrement de la déclaration worker.
pub const STATUS_WORKER_DECLARATION_RECORDED: &str = "WORKER_DECLARATION_RECORDED";

/// Plafond strict en octets pour les requêtes JSON envoyées à AIFM C12 (`4 KiB`).
pub const MAX_REQUEST_BYTES: usize = 4_096;

/// Plafond strict en octets pour la réponse manifeste de `/fetch` (`2 MiB`).
pub const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;

/// Plafond strict en octets des octets bruts décodés du workflow (`1 MiB`).
pub const MAX_WORKFLOW_BYTES: usize = 1_048_576;

/// Plafond strict en octets pour la réponse reçu de `/acknowledge` et `/acknowledgement` (`16 KiB`).
pub const MAX_RECEIPT_BYTES: usize = 16 * 1024;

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

/// Manifeste complet retourné par `POST /internal/v1/worker-missions/fetch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerMissionManifest {
    /// Identifiant de contrat (`aifm.worker-mission.v1`).
    pub schema_version: String,
    /// Attribution vérifiée côté AIFM.
    pub mission: ManifestMission,
    /// Publication de workflow figée.
    pub workflow: ManifestWorkflow,
    /// Identifiant UUID de l'admission Guard courante rapprochée par AIFM.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub admission_id: String,
}

impl WorkerMissionManifest {
    /// Décode les octets du workflow depuis `workflow.content_base64`, borne la taille à `1 MiB`
    /// et vérifie que le SHA-256 calculé coïncide exactement avec `workflow.digest`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si le Base64 est invalide, vide, dépasse
    /// `1 MiB`, n'est pas de l'UTF-8 valide ou si son SHA-256 diffère de `workflow.digest`.
    pub fn decode_and_verify_workflow_utf8(
        &self,
    ) -> Result<(String, Sha256Digest), BootstrapError> {
        if self.schema_version != SCHEMA_MANIFEST_V1 {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "schema_version manifeste inattendu '{}' (attendu '{SCHEMA_MANIFEST_V1}')",
                    self.schema_version
                ),
            });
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

/// Corps d'erreur fermé retourné par les endpoints AIFM C12.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerMissionError {
    /// Identifiant de contrat (`aifm.worker-mission-error.v1`).
    pub schema_version: String,
    /// Code d'erreur public stable.
    pub code: String,
    /// Indique si la requête peut être retentée à l'identique (`503`).
    pub retryable: bool,
}

/// Sérialise une requête vers JSON compact en appliquant le plafond strict `MAX_REQUEST_BYTES`.
///
/// # Errors
/// Retourne [`BootstrapError::IntegrityViolation`] si la sérialisation échoue ou dépasse `4 KiB`.
pub fn encode_bounded_request<T: Serialize>(value: &T) -> Result<Vec<u8>, BootstrapError> {
    let encoded = serde_json::to_vec(value).map_err(|err| BootstrapError::IntegrityViolation {
        reason: format!("sérialisation requête JSON impossible : {err}"),
    })?;
    if encoded.is_empty() || encoded.len() > MAX_REQUEST_BYTES {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "taille de requête hors bornes ({} octets, max {MAX_REQUEST_BYTES})",
                encoded.len()
            ),
        });
    }
    Ok(encoded)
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

fn decode_strict_bounded<T>(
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

fn deserialize_positive_i64<'de, D>(deserializer: D) -> Result<i64, D::Error>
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

fn deserialize_workflow_name<'de, D>(deserializer: D) -> Result<String, D::Error>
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
    if raw.is_empty() || raw.len() > 256 {
        return Err(de::Error::custom(
            "published_by doit contenir entre 1 et 256 octets",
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

fn deserialize_non_blank_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    if raw.is_empty() || raw.len() > 256 || raw.chars().all(char::is_whitespace) {
        return Err(de::Error::custom(
            "instance_id doit être une chaîne non vide d'au plus 256 caractères",
        ));
    }
    Ok(raw)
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
}
