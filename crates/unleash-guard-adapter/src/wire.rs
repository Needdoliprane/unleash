// SPDX-License-Identifier: Apache-2.0
//! Protocole HTTP/JSON canonique fermé, filtre anti-fuites et HMAC-SHA256 RFC 8785 (`F017`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq as _;
use unleash_action_broker::{
    GuardApprovalResolution, GuardConstraint, GuardEvaluateRequest as BrokerGuardEvaluateRequest,
    GuardSubjectActionRequest, GuardSubjectSnapshot, IsolationCapability, SubjectKind,
};
use unleash_domain::ActionId;
use unleash_protocol::{canonical_sha256, from_json_str_strict};
use zeroize::Zeroizing;

use crate::error::GuardAdapterError;

/// Plus grand entier représentable exactement en IEEE 754 binary64 (RFC 8785 / I-JSON).
pub const MAX_SAFE_JSON_INTEGER: u64 = (1_u64 << 53) - 1;

/// Longueur maximale d'un identifiant `actor_id` dans une requête de révocation.
pub const MAX_ACTOR_ID_LEN: usize = 256;

/// Nombre maximal d'attributs admis dans [`GuardEvaluateRequest`].
pub const MAX_ATTRIBUTE_COUNT: usize = 64;

/// Longueur maximale d'une clé d'attribut.
pub const MAX_ATTRIBUTE_KEY_LEN: usize = 128;

/// Longueur maximale d'une valeur d'attribut.
pub const MAX_ATTRIBUTE_VALUE_LEN: usize = 4_096;

/// Longueur maximale des champs textuels fermés du protocole wire.
pub const MAX_WIRE_STR_LEN: usize = 512;

/// Nombre maximal de contraintes `Allow` acceptées sur le fil.
pub const MAX_WIRE_CONSTRAINTS: usize = 64;

/// Nombre maximal de références de ressources explicites dans [`GuardEvaluateRequestV1_1`].
pub const MAX_WIRE_RESOURCES: usize = 64;

/// Longueur maximale du verbe d'action dans [`GuardEvaluateRequestV1_1`].
pub const MAX_WIRE_VERB_LEN: usize = 128;

/// Profondeur maximale d'inspection récursive d'une chaîne ressemblant à du JSON.
const MAX_JSON_INSPECT_DEPTH: usize = 32;

/// Séparateur de domaine HMAC-SHA256 pour [`GuardEvaluateResponse`].
pub const GUARD_EVALUATE_RESPONSE_HMAC_DOMAIN: &[u8] = b"unleash.guard.evaluate_response.v1\0";

/// Séparateur de domaine HMAC-SHA256 pour [`GuardEvaluateResponseV1_1`].
pub const GUARD_EVALUATE_RESPONSE_V1_1_HMAC_DOMAIN: &[u8] =
    b"unleash.guard.evaluate_response.v1_1\0";

/// Séparateur de domaine HMAC-SHA256 pour [`GuardHealthResponse`].
pub const GUARD_HEALTH_RESPONSE_HMAC_DOMAIN: &[u8] = b"unleash.guard.health_response.v1\0";

/// Séparateur de domaine HMAC-SHA256 pour [`GuardHealthResponseV1_1`].
pub const GUARD_HEALTH_RESPONSE_V1_1_HMAC_DOMAIN: &[u8] = b"unleash.guard.health_response.v1_1\0";

/// Séparateur de domaine HMAC-SHA256 pour [`WireCapabilitiesResponse`].
pub const GUARD_CAPABILITIES_RESPONSE_HMAC_DOMAIN: &[u8] =
    b"unleash.guard.capabilities_response.v1\0";

/// Séparateur de domaine HMAC-SHA256 pour [`WireRevocationResponse`].
pub const GUARD_REVOCATION_RESPONSE_HMAC_DOMAIN: &[u8] = b"unleash.guard.revocation_response.v1\0";

/// Séparateur de domaine HMAC-SHA256 pour [`WirePolicySummaryResponse`].
pub const GUARD_POLICY_SUMMARY_RESPONSE_HMAC_DOMAIN: &[u8] =
    b"unleash.guard.policy_summary_response.v1\0";

/// Séparateur de domaine HMAC-SHA256 pour [`WireAuditReferenceResponse`].
pub const GUARD_AUDIT_RESPONSE_HMAC_DOMAIN: &[u8] = b"unleash.guard.audit_response.v1\0";

/// Décision fermée retournée sur le fil par AI-Guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireGuardDecision {
    /// Action autorisée par la politique distante.
    Allow,
    /// Action refusée par la politique distante.
    Deny,
    /// Action subordonnée à une approbation humaine.
    RequireApproval,
}

/// Statut de santé fermé retourné par `GET /v1/health`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireHealthStatus {
    /// Service sain et opérationnel.
    Healthy,
    /// Service partiellement dégradé.
    Degraded,
    /// Service indisponible.
    Unavailable,
}

/// Requête JSON canonique envoyée à `POST /v1/evaluate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardEvaluateRequest {
    /// Version de schéma épinglée (ex. `unleash.guard.v1`).
    pub schema_version: String,
    /// Identifiant unique de corrélation de requête.
    pub request_id: String,
    /// Identifiant durable de l'action.
    pub action_id: ActionId,
    /// Classe d'effet normalisée de l'action.
    pub action_kind: String,
    /// Périmètre cible normalisé sans secret.
    pub target_scope: String,
    /// Digest canonique de la politique engagée.
    pub policy_digest: String,
    /// Digest canonique de l'intention d'action.
    pub intent_digest: String,
    /// Attributs complémentaires expurgés (jamais d'octets de secret).
    pub attributes: BTreeMap<String, String>,
}

impl GuardEvaluateRequest {
    /// Construit et valide une requête wire expurgée de tout secret.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::InvalidRequest`] ou [`GuardAdapterError::SensitiveAttributeRejected`]
    /// si un champ ou attribut porte un secret brut ou viole les bornes.
    #[expect(
        clippy::too_many_arguments,
        reason = "Wire DTO explicit constructor covering all closed contract fields"
    )]
    pub fn new(
        schema_version: impl Into<String>,
        request_id: impl Into<String>,
        action_id: ActionId,
        action_kind: impl Into<String>,
        target_scope: impl Into<String>,
        policy_digest: impl Into<String>,
        intent_digest: impl Into<String>,
        attributes: BTreeMap<String, String>,
    ) -> Result<Self, GuardAdapterError> {
        validate_attributes(&attributes)?;
        let req = Self {
            schema_version: schema_version.into(),
            request_id: request_id.into(),
            action_id,
            action_kind: action_kind.into(),
            target_scope: target_scope.into(),
            policy_digest: policy_digest.into(),
            intent_digest: intent_digest.into(),
            attributes,
        };
        req.validate()?;
        Ok(req)
    }

    /// Projette de façon déterministe une requête interne [`BrokerGuardEvaluateRequest`] en DTO wire.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si la canonisation échoue ou si un champ contient un secret brut.
    pub fn from_broker_request(
        req: &BrokerGuardEvaluateRequest,
        schema_version: &str,
        request_id: String,
        mapping_profile_id: &str,
    ) -> Result<Self, GuardAdapterError> {
        let target_scope = format_target_scope(req);
        let policy_digest = compute_policy_digest(req, mapping_profile_id)?;

        let mut attributes = BTreeMap::new();
        attributes.insert(String::from("evaluation_id"), req.evaluation_id.to_string());
        attributes.insert(String::from("verb"), req.verb.clone());
        attributes.insert(
            String::from("action_deadline_ms"),
            req.action_deadline.as_i64().to_string(),
        );
        attributes.insert(
            String::from("isolation_mode"),
            req.isolation_requirements.mode.as_str().to_owned(),
        );
        attributes.insert(
            String::from("resource_count"),
            req.resource_refs.len().to_string(),
        );
        project_subject_attributes(&req.subject, &mut attributes)?;
        project_approval_resolution_attributes(
            req.previous_evaluation_id.as_deref(),
            req.approval_resolution.as_ref(),
            &mut attributes,
        )?;
        project_data_workspace_attributes(
            req.data_workspace_id.as_deref(),
            req.data_workspace_slug.as_deref(),
            &mut attributes,
        )?;

        // Vérifier toutes les références de ressource contre les marqueurs sensibles avant sérialisation.
        for (idx, resource) in req.resource_refs.iter().enumerate() {
            let field = format!("resource_ref_{idx}");
            check_no_sensitive_text(&field, resource)?;
            if attributes.len() < MAX_ATTRIBUTE_COUNT {
                attributes.insert(field, resource.clone());
            }
        }

        Self::new(
            schema_version,
            request_id,
            req.action_id,
            req.effects_class.as_str(),
            target_scope,
            policy_digest,
            req.payload_digest.as_prefixed_str(),
            attributes,
        )
    }

    /// Valide tous les champs et attributs de la requête avant sérialisation ou envoi réseau.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si un champ est vide, hors bornes ou porteur d'un secret.
    pub fn validate(&self) -> Result<(), GuardAdapterError> {
        validate_non_empty_wire_field("schema_version", &self.schema_version, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field("request_id", &self.request_id, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field("action_kind", &self.action_kind, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field("target_scope", &self.target_scope, MAX_ATTRIBUTE_VALUE_LEN)?;
        validate_non_empty_wire_field("policy_digest", &self.policy_digest, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field("intent_digest", &self.intent_digest, MAX_WIRE_STR_LEN)?;

        check_no_sensitive_text("action_kind", &self.action_kind)?;
        check_no_sensitive_text("target_scope", &self.target_scope)?;
        check_no_sensitive_text("policy_digest", &self.policy_digest)?;
        check_no_sensitive_text("intent_digest", &self.intent_digest)?;
        validate_attributes(&self.attributes)?;
        Ok(())
    }
}

#[derive(Serialize)]
struct CanonicalEvaluateResponsePayload<'a> {
    schema_version: &'a str,
    request_id: &'a str,
    decision: WireGuardDecision,
    evaluation_id: &'a str,
    policy_version: &'a str,
    reason_code: &'a str,
    reason_message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at_ms: Option<i64>,
    constraints: &'a [GuardConstraint],
}

/// Réponse JSON fermée renvoyée par `POST /v1/evaluate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardEvaluateResponse {
    /// Version de schéma annoncée par la réponse.
    pub schema_version: String,
    /// Identifiant de requête corrélé.
    pub request_id: String,
    /// Décision fermée du garde.
    pub decision: WireGuardDecision,
    /// Identifiant distant d'évaluation.
    pub evaluation_id: String,
    /// Version de politique appliquée par le garde.
    pub policy_version: String,
    /// Code de raison normalisé.
    pub reason_code: String,
    /// Message lisible sans secret.
    pub reason_message: String,
    /// Expiration optionnelle en millisecondes UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    /// Contraintes additionnelles imposées par AI-Guard sur `Allow` (honorées par `ActionBroker`).
    #[serde(default)]
    pub constraints: Vec<GuardConstraint>,
    /// Signature HMAC-SHA256 hexadécimale sur le domaine + forme canonique RFC 8785.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_sha256: Option<String>,
}

impl GuardEvaluateResponse {
    /// Sérialise le payload canonique RFC 8785 (hors `signature_sha256`) soumis à HMAC-SHA256.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si `serde_jcs` échoue.
    pub fn canonical_signing_bytes(&self) -> Result<Vec<u8>, GuardAdapterError> {
        let payload = CanonicalEvaluateResponsePayload {
            schema_version: &self.schema_version,
            request_id: &self.request_id,
            decision: self.decision,
            evaluation_id: &self.evaluation_id,
            policy_version: &self.policy_version,
            reason_code: &self.reason_code,
            reason_message: &self.reason_message,
            expires_at_ms: self.expires_at_ms,
            constraints: &self.constraints,
        };
        serde_jcs::to_vec(&payload).map_err(|e| GuardAdapterError::CanonicalizationFailed {
            detail: e.to_string(),
        })
    }

    /// Signe la réponse en place avec la clé HMAC-SHA256 et le domaine [`GUARD_EVALUATE_RESPONSE_HMAC_DOMAIN`].
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si la clé est vide ou JCS échoue.
    pub fn sign_hmac(&mut self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        let tag =
            hmac_sha256_hex_with_domain(key, GUARD_EVALUATE_RESPONSE_HMAC_DOMAIN, &canonical)?;
        self.signature_sha256 = Some(tag);
        Ok(())
    }

    /// Vérifie la signature HMAC-SHA256 canonique avec séparation de domaine en temps constant.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::Unauthorized`] si la signature est absente, malformée
    /// ou ne correspond pas au payload canonique RFC 8785.
    pub fn verify_hmac(&self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let Some(signature) = &self.signature_sha256 else {
            return Err(GuardAdapterError::Unauthorized {
                reason: String::from("signature HMAC-SHA256 manquante dans la réponse AI-Guard"),
            });
        };
        let canonical = self.canonical_signing_bytes()?;
        verify_hmac_sha256_hex_with_domain(
            key,
            GUARD_EVALUATE_RESPONSE_HMAC_DOMAIN,
            &canonical,
            signature,
        )
    }

    /// Désérialise strictement une réponse JSON (clés dupliquées et champs inconnus refusés).
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::MalformedResponse`] si le JSON est invalide ou incomplet.
    pub fn parse_strict(json_str: &str) -> Result<Self, GuardAdapterError> {
        from_json_str_strict(json_str).map_err(|e| GuardAdapterError::MalformedResponse {
            detail: format!("réponse d'évaluation JSON invalide : {e}"),
        })
    }
}

#[derive(Serialize)]
struct CanonicalHealthResponsePayload<'a> {
    schema_version: &'a str,
    status: WireHealthStatus,
    contract_version: &'a str,
    policy_version: &'a str,
    checked_at_ms: i64,
}

/// Réponse JSON fermée renvoyée par `GET /v1/health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardHealthResponse {
    /// Version de schéma de la réponse santé.
    pub schema_version: String,
    /// Statut de santé fermé.
    pub status: WireHealthStatus,
    /// Version de contrat supportée par le service distant.
    pub contract_version: String,
    /// Version courante de politique côté garde.
    pub policy_version: String,
    /// Horodatage UTC de la vérification en millisecondes.
    pub checked_at_ms: i64,
    /// Signature HMAC-SHA256 hexadécimale optionnelle sur le domaine [`GUARD_HEALTH_RESPONSE_HMAC_DOMAIN`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_sha256: Option<String>,
}

impl GuardHealthResponse {
    /// Sérialise le payload canonique RFC 8785 (hors `signature_sha256`) soumis à HMAC-SHA256.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si `serde_jcs` échoue.
    pub fn canonical_signing_bytes(&self) -> Result<Vec<u8>, GuardAdapterError> {
        let payload = CanonicalHealthResponsePayload {
            schema_version: &self.schema_version,
            status: self.status,
            contract_version: &self.contract_version,
            policy_version: &self.policy_version,
            checked_at_ms: self.checked_at_ms,
        };
        serde_jcs::to_vec(&payload).map_err(|e| GuardAdapterError::CanonicalizationFailed {
            detail: e.to_string(),
        })
    }

    /// Signe la réponse santé en place avec [`GUARD_HEALTH_RESPONSE_HMAC_DOMAIN`].
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si la clé est vide ou JCS échoue.
    pub fn sign_hmac(&mut self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        let tag = hmac_sha256_hex_with_domain(key, GUARD_HEALTH_RESPONSE_HMAC_DOMAIN, &canonical)?;
        self.signature_sha256 = Some(tag);
        Ok(())
    }

    /// Vérifie la signature HMAC-SHA256 canonique de la réponse santé en temps constant.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::Unauthorized`] si la signature est absente ou invalide.
    pub fn verify_hmac(&self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let Some(signature) = &self.signature_sha256 else {
            return Err(GuardAdapterError::Unauthorized {
                reason: String::from(
                    "signature HMAC-SHA256 manquante dans la réponse santé AI-Guard",
                ),
            });
        };
        let canonical = self.canonical_signing_bytes()?;
        verify_hmac_sha256_hex_with_domain(
            key,
            GUARD_HEALTH_RESPONSE_HMAC_DOMAIN,
            &canonical,
            signature,
        )
    }

    /// Désérialise strictement une réponse santé JSON (clés dupliquées et champs inconnus refusés).
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::MalformedResponse`] si le JSON est invalide ou incomplet.
    pub fn parse_strict(json_str: &str) -> Result<Self, GuardAdapterError> {
        parse_strict_dto("santé", json_str)
    }
}

/// Sujet structuré émis dans [`GuardEvaluateRequestV1_1`] (`unleash.guard.v1.1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubjectV1_1 {
    /// Catégorie fermée (`"invocation"`, `"replay"`, `"control_plane"`).
    pub kind: String,
    /// Clé canonique de révocation/identité principale (`agent:...` > `replay_worker:...` > `invocation:...` > `principal:...`).
    pub canonical_key: String,
    /// Identifiant du principal authentifié.
    pub principal_id: String,
    /// Référence causale non vide.
    pub cause_ref: String,
    /// Identifiant d'invocation (`Invocation` uniquement).
    #[serde(default)]
    pub invocation_id: Option<String>,
    /// Identifiant de tentative (`Invocation` uniquement).
    #[serde(default)]
    pub attempt_id: Option<String>,
    /// Identifiant de worker de replay (`Replay` uniquement).
    #[serde(default)]
    pub replay_worker_id: Option<String>,
    /// Identifiant d'agent (`Invocation` uniquement).
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Identifiant de mission associée.
    #[serde(default)]
    pub mission_id: Option<String>,
    /// Identifiant de rôle éventuel.
    #[serde(default)]
    pub role_id: Option<String>,
    /// Version strictement positive du rôle éventuel.
    #[serde(default)]
    pub role_version: Option<u64>,
}

impl SubjectV1_1 {
    fn from_broker_subject(subject: &GuardSubjectSnapshot) -> Result<Self, GuardAdapterError> {
        validate_subject_snapshot_consistency(subject)?;
        let invocation_id = subject.invocation_id.map(|id| id.to_string());
        let attempt_id = subject.attempt_id.map(|id| id.to_string());
        let replay_worker_id = subject.replay_worker_id.map(|id| id.to_string());
        let agent_id = subject.agent_id.map(|id| id.to_string());
        let mission_id = subject.mission_id.map(|id| id.to_string());
        let principal_id = subject.principal_id.as_str().to_owned();
        let canonical_key = if let Some(ref id) = agent_id {
            format!("agent:{id}")
        } else if let Some(ref id) = replay_worker_id {
            format!("replay_worker:{id}")
        } else if let Some(ref id) = invocation_id {
            format!("invocation:{id}")
        } else {
            format!("principal:{principal_id}")
        };
        let (role_id, role_version) = match &subject.role_version {
            Some(role) => (Some(role.role_id.clone()), Some(role.version)),
            None => (None, None),
        };
        Ok(Self {
            kind: subject_kind_wire_str(subject.kind).to_owned(),
            canonical_key,
            principal_id,
            cause_ref: subject.cause_ref.clone(),
            invocation_id,
            attempt_id,
            replay_worker_id,
            agent_id,
            mission_id,
            role_id,
            role_version,
        })
    }

    fn validate(&self) -> Result<(), GuardAdapterError> {
        if !matches!(
            self.kind.as_str(),
            "invocation" | "replay" | "control_plane"
        ) {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("subject.kind invalide en v1.1"),
            });
        }
        validate_non_empty_wire_field(
            "subject.canonical_key",
            &self.canonical_key,
            MAX_WIRE_STR_LEN,
        )?;
        validate_non_empty_wire_field(
            "subject.principal_id",
            &self.principal_id,
            MAX_WIRE_STR_LEN,
        )?;
        validate_non_empty_wire_field("subject.cause_ref", &self.cause_ref, MAX_WIRE_STR_LEN)?;
        check_no_sensitive_text("subject.canonical_key", &self.canonical_key)?;
        check_no_sensitive_text("subject.principal_id", &self.principal_id)?;
        check_no_sensitive_text("subject.cause_ref", &self.cause_ref)?;
        for (label, opt) in [
            ("subject.invocation_id", &self.invocation_id),
            ("subject.attempt_id", &self.attempt_id),
            ("subject.replay_worker_id", &self.replay_worker_id),
            ("subject.agent_id", &self.agent_id),
            ("subject.mission_id", &self.mission_id),
            ("subject.role_id", &self.role_id),
        ] {
            if let Some(val) = opt {
                validate_non_empty_wire_field(label, val, MAX_WIRE_STR_LEN)?;
                check_no_sensitive_text(label, val)?;
            }
        }
        if self.role_version == Some(0) || (self.role_id.is_some() != self.role_version.is_some()) {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("role_id/role_version incohérent ou version nulle en v1.1"),
            });
        }
        if (self.kind != "invocation"
            && (self.agent_id.is_some()
                || self.invocation_id.is_some()
                || self.attempt_id.is_some()))
            || (self.kind != "replay" && self.replay_worker_id.is_some())
        {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("identifiants de sujet incompatibles avec subject.kind"),
            });
        }
        let expected_prefix = if let Some(ref id) = self.agent_id {
            format!("agent:{id}")
        } else if let Some(ref id) = self.replay_worker_id {
            format!("replay_worker:{id}")
        } else if let Some(ref id) = self.invocation_id {
            format!("invocation:{id}")
        } else {
            format!("principal:{}", self.principal_id)
        };
        if self.canonical_key != expected_prefix {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from(
                    "subject.canonical_key discordant avec les identifiants typés",
                ),
            });
        }
        Ok(())
    }
}

/// Exigences d'isolation structurées portées par [`GuardEvaluateRequestV1_1`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IsolationRequirementsV1_1 {
    /// Mode d'isolation (`"standard"` ou `"strict"`).
    pub mode: String,
    /// Indique si le confinement OS du processus est requis.
    pub require_process_confinement: bool,
    /// Liste fermée des capacités d'isolation exigées.
    pub required_capabilities: Vec<String>,
}

impl IsolationRequirementsV1_1 {
    fn from_broker(reqs: &unleash_action_broker::IsolationRequirements) -> Self {
        Self {
            mode: reqs.mode.as_str().to_owned(),
            require_process_confinement: reqs.require_process_confinement,
            required_capabilities: reqs
                .required_capabilities
                .iter()
                .map(|c| isolation_capability_wire_str(*c).to_owned())
                .collect(),
        }
    }

    fn validate(&self) -> Result<(), GuardAdapterError> {
        if !matches!(self.mode.as_str(), "standard" | "strict") {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("isolation_requirements.mode invalide"),
            });
        }
        if self.mode == "strict" && !self.require_process_confinement {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("mode strict exige require_process_confinement = true"),
            });
        }
        for cap in &self.required_capabilities {
            if !matches!(
                cap.as_str(),
                "filesystem_write_scoping"
                    | "forbidden_paths_read_deny"
                    | "network_egress_proxy_only"
                    | "clean_environment"
                    | "subprocess_inheritance"
            ) {
                return Err(GuardAdapterError::InvalidRequest {
                    reason: String::from("capacité d'isolation inconnue en v1.1"),
                });
            }
        }
        Ok(())
    }
}

/// Résolution d'approbation humaine Phase 2 structurée dans [`GuardEvaluateRequestV1_1`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalResolutionV1_1 {
    /// Identifiant unique du reçu d'approbation (`C15`).
    pub approval_id: String,
    /// Identifiant exact (`evaluation_id`) retourné par AI-Guard lors de la Phase 1 (`RequireApproval`).
    pub previous_evaluation_id: String,
    /// Décision humaine fermée (`"approved"` ou `"denied"`).
    pub decision: String,
    /// Identifiant de l'opérateur humain ayant tranché.
    pub actor_id: String,
    /// Horodatage UTC (> 0) de la décision en millisecondes.
    pub decided_at_ms: i64,
    /// Justification optionnelle expurgée (`<= 512` octets ; omise si vide/blanche).
    #[serde(default)]
    pub note: Option<String>,
    /// Empreinte canonique RFC 8785 (`sha256:...`) de la décision d'approbation.
    pub approval_digest: String,
}

impl ApprovalResolutionV1_1 {
    fn from_broker(
        request_previous_eval_id: Option<&str>,
        approval: &GuardApprovalResolution,
    ) -> Result<Self, GuardAdapterError> {
        if let Some(req_prev) = request_previous_eval_id
            && req_prev != approval.previous_evaluation_id
        {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from(
                    "previous_evaluation_id discordant entre GuardEvaluateRequest et approval_resolution",
                ),
            });
        }
        let note = approval
            .note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let wire = Self {
            approval_id: approval.approval_id.clone(),
            previous_evaluation_id: approval.previous_evaluation_id.clone(),
            decision: approval.decision.as_wire_str().to_owned(),
            actor_id: approval.actor_id.as_str().to_owned(),
            decided_at_ms: approval.decided_at_ms.as_i64(),
            note,
            approval_digest: approval.approval_digest.as_prefixed_str(),
        };
        wire.validate()?;
        Ok(wire)
    }

    fn validate(&self) -> Result<(), GuardAdapterError> {
        validate_non_empty_wire_field("approval_id", &self.approval_id, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field(
            "previous_evaluation_id",
            &self.previous_evaluation_id,
            MAX_WIRE_STR_LEN,
        )?;
        validate_non_empty_wire_field("approval.actor_id", &self.actor_id, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field(
            "approval.approval_digest",
            &self.approval_digest,
            MAX_WIRE_STR_LEN,
        )?;
        if !matches!(self.decision.as_str(), "approved" | "denied") {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("approval_resolution.decision invalide"),
            });
        }
        if self.decided_at_ms <= 0 {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("approval_resolution.decided_at_ms doit être > 0"),
            });
        }
        check_no_sensitive_text("approval_id", &self.approval_id)?;
        check_no_sensitive_text("previous_evaluation_id", &self.previous_evaluation_id)?;
        check_no_sensitive_text("approval_actor_id", &self.actor_id)?;
        check_no_sensitive_text("approval_digest", &self.approval_digest)?;
        if let Some(note) = &self.note {
            validate_non_empty_wire_field("approval_note", note, MAX_WIRE_STR_LEN)?;
            check_no_sensitive_text("approval_note", note)?;
        }
        Ok(())
    }
}

/// Requête JSON structurée envoyée à `POST /v1/evaluate` sous `unleash.guard.v1.1` (`ADR-25`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardEvaluateRequestV1_1 {
    /// Version de schéma négociée (`unleash.guard.v1.1`).
    pub schema_version: String,
    /// Identifiant unique de requête HTTP.
    pub request_id: String,
    /// Identifiant d'évaluation durable côté broker Unleash.
    pub authorization_evaluation_id: String,
    /// Identifiant durable de l'action.
    pub action_id: ActionId,
    /// Classe d'effet fermée de l'action.
    pub action_kind: String,
    /// Verbe typé de l'action (`<= 128` octets).
    pub verb: String,
    /// Sujet structuré et authentifié (jamais dupliqué dans `attributes`).
    pub subject: SubjectV1_1,
    /// Périmètre cible normalisé.
    pub target_scope: String,
    /// Liste bornée (<= 64) des références de ressources expurgées.
    pub resources: Vec<String>,
    /// Nombre total réel de ressources déclarées (peut dépasser `resources.len()` si > 64).
    pub resource_count: u64,
    /// Digest canonique de la politique engagée.
    pub policy_digest: String,
    /// Digest canonique de l'intention d'action.
    pub intent_digest: String,
    /// Échéance limite UTC en millisecondes (> 0).
    pub action_deadline_ms: i64,
    /// Exigences d'isolation OS structurées.
    pub isolation_requirements: IsolationRequirementsV1_1,
    /// Résolution d'approbation humaine en Phase 2 (`None` en Phase 1).
    #[serde(default)]
    pub approval_resolution: Option<ApprovalResolutionV1_1>,
    /// Attributs complémentaires sans aucune clé d'identité de sujet.
    #[serde(default)]
    pub attributes: BTreeMap<String, String>,
}

impl GuardEvaluateRequestV1_1 {
    /// Projette et valide une [`BrokerGuardEvaluateRequest`] au format `unleash.guard.v1.1`.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si un champ viole les bornes v1.1 ou contient un secret.
    pub fn from_broker_request(
        req: &BrokerGuardEvaluateRequest,
        schema_version: &str,
        request_id: String,
        mapping_profile_id: &str,
    ) -> Result<Self, GuardAdapterError> {
        let subject = SubjectV1_1::from_broker_subject(&req.subject)?;
        let target_scope = format_target_scope(req);
        let policy_digest = compute_policy_digest(req, mapping_profile_id)?;
        let isolation_requirements =
            IsolationRequirementsV1_1::from_broker(&req.isolation_requirements);
        let approval_resolution = req
            .approval_resolution
            .as_ref()
            .map(|approval| {
                ApprovalResolutionV1_1::from_broker(req.previous_evaluation_id.as_deref(), approval)
            })
            .transpose()?;

        let mut resources = Vec::with_capacity(req.resource_refs.len().min(MAX_WIRE_RESOURCES));
        for (idx, resource) in req.resource_refs.iter().enumerate() {
            let field = format!("resource_ref_{idx}");
            check_no_sensitive_text(&field, resource)?;
            if resources.len() < MAX_WIRE_RESOURCES {
                resources.push(resource.clone());
            }
        }
        let resource_count = u64::try_from(req.resource_refs.len()).map_err(|_| {
            GuardAdapterError::InvalidRequest {
                reason: String::from("resource_count hors plage u64"),
            }
        })?;

        let mut attributes = BTreeMap::new();
        if let Some(skill) = &req.subject.skill_version {
            if skill.skill_id.trim().is_empty() || skill.version == 0 {
                return Err(GuardAdapterError::InvalidRequest {
                    reason: String::from(
                        "skill_version exige un skill_id non vide et une version > 0",
                    ),
                });
            }
            attributes.insert(String::from("skill_id"), skill.skill_id.clone());
            attributes.insert(String::from("skill_version"), skill.version.to_string());
        }
        project_data_workspace_attributes(
            req.data_workspace_id.as_deref(),
            req.data_workspace_slug.as_deref(),
            &mut attributes,
        )?;

        let wire_req = Self {
            schema_version: schema_version.to_owned(),
            request_id,
            authorization_evaluation_id: req.evaluation_id.to_string(),
            action_id: req.action_id,
            action_kind: req.effects_class.as_str().to_owned(),
            verb: req.verb.clone(),
            subject,
            target_scope,
            resources,
            resource_count,
            policy_digest,
            intent_digest: req.payload_digest.as_prefixed_str(),
            action_deadline_ms: req.action_deadline.as_i64(),
            isolation_requirements,
            approval_resolution,
            attributes,
        };
        wire_req.validate()?;
        Ok(wire_req)
    }

    /// Valide strictement tous les champs structurés, l'absence de secrets et l'absence de
    /// clés de sujet dupliquées dans `attributes`.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] en cas de champ invalide, hors bornes ou sensible.
    pub fn validate(&self) -> Result<(), GuardAdapterError> {
        validate_non_empty_wire_field("schema_version", &self.schema_version, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field("request_id", &self.request_id, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field(
            "authorization_evaluation_id",
            &self.authorization_evaluation_id,
            MAX_WIRE_STR_LEN,
        )?;
        validate_non_empty_wire_field("action_kind", &self.action_kind, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field("verb", &self.verb, MAX_WIRE_VERB_LEN)?;
        validate_non_empty_wire_field("target_scope", &self.target_scope, MAX_ATTRIBUTE_VALUE_LEN)?;
        validate_non_empty_wire_field("policy_digest", &self.policy_digest, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field("intent_digest", &self.intent_digest, MAX_WIRE_STR_LEN)?;
        if self.action_deadline_ms <= 0 {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("action_deadline_ms doit être > 0 en v1.1"),
            });
        }
        check_no_sensitive_text("action_kind", &self.action_kind)?;
        check_no_sensitive_text("verb", &self.verb)?;
        check_no_sensitive_text("target_scope", &self.target_scope)?;
        check_no_sensitive_text("policy_digest", &self.policy_digest)?;
        check_no_sensitive_text("intent_digest", &self.intent_digest)?;

        self.subject.validate()?;
        self.isolation_requirements.validate()?;
        if let Some(approval) = &self.approval_resolution {
            approval.validate()?;
        }

        if self.resources.len() > MAX_WIRE_RESOURCES {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("resources dépasse le plafond de 64 éléments en v1.1"),
            });
        }
        let visible = u64::try_from(self.resources.len()).unwrap_or(u64::MAX);
        if self.resource_count < visible {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("resource_count inférieur à resources.len()"),
            });
        }
        for (idx, resource) in self.resources.iter().enumerate() {
            let field = format!("resources[{idx}]");
            validate_non_empty_wire_field(&field, resource, MAX_ATTRIBUTE_VALUE_LEN)?;
            check_no_sensitive_text(&field, resource)?;
        }

        validate_attributes(&self.attributes)?;
        if self.attributes.keys().any(|k| is_v1_1_subject_attr_key(k)) {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from(
                    "clé d'identité sujet interdite dans attributes v1.1 (utiliser request.subject)",
                ),
            });
        }
        Ok(())
    }
}

/// Entrée structurée de motif incluse dans [`GuardEvaluateResponseV1_1::reasons`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReasonEntryV1_1 {
    /// Code machine normalisé du motif.
    pub code: String,
    /// Message lisible sans secret.
    pub message: String,
    /// Source de décision (`"policy"`, `"revocation"`, `"approval"`, etc.).
    pub source: String,
}

#[derive(Serialize)]
struct CanonicalEvaluateResponseV1_1Payload<'a> {
    schema_version: &'a str,
    request_id: &'a str,
    authorization_evaluation_id: &'a str,
    decision: WireGuardDecision,
    evaluation_id: &'a str,
    policy_version: &'a str,
    policy_revision: u64,
    reason_code: &'a str,
    reason_message: &'a str,
    reasons: &'a [ReasonEntryV1_1],
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at_ms: Option<i64>,
    constraints: &'a [GuardConstraint],
    audit_ref: &'a str,
    request_hash: &'a str,
}

/// Réponse JSON fermée renvoyée par `POST /v1/evaluate` sous `unleash.guard.v1.1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardEvaluateResponseV1_1 {
    /// Version de schéma attendue (`unleash.guard.v1.1`).
    pub schema_version: String,
    /// Identifiant de requête HTTP corrélé.
    pub request_id: String,
    /// Identifiant d'évaluation Unleash corrélé.
    pub authorization_evaluation_id: String,
    /// Décision fermée du garde (`allow`, `deny`, `require_approval`).
    pub decision: WireGuardDecision,
    /// Identifiant durable d'évaluation émis par AI-Guard (utilisé en Phase 2 comme `previous_evaluation_id`).
    pub evaluation_id: String,
    /// Version textuelle de politique appliquée.
    pub policy_version: String,
    /// Révision numérique de politique appliquée.
    pub policy_revision: u64,
    /// Code principal normalisé de décision.
    pub reason_code: String,
    /// Message lisible principal sans secret.
    pub reason_message: String,
    /// Liste structurée des motifs évalués.
    pub reasons: Vec<ReasonEntryV1_1>,
    /// Expiration optionnelle UTC en millisecondes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    /// Contraintes optionnelles attachées à `Allow`.
    #[serde(default)]
    pub constraints: Vec<GuardConstraint>,
    /// Référence durable d'audit émise par AI-Guard.
    pub audit_ref: String,
    /// Empreinte canonique de requête calculée par AI-Guard.
    pub request_hash: String,
    /// Signature HMAC-SHA256 hexadécimale sur [`GUARD_EVALUATE_RESPONSE_V1_1_HMAC_DOMAIN`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_sha256: Option<String>,
}

impl GuardEvaluateResponseV1_1 {
    /// Sérialise le payload canonique RFC 8785 (hors `signature_sha256`) soumis à HMAC-SHA256 v1.1.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si `serde_jcs` échoue.
    pub fn canonical_signing_bytes(&self) -> Result<Vec<u8>, GuardAdapterError> {
        jcs_bytes(&CanonicalEvaluateResponseV1_1Payload {
            schema_version: &self.schema_version,
            request_id: &self.request_id,
            authorization_evaluation_id: &self.authorization_evaluation_id,
            decision: self.decision,
            evaluation_id: &self.evaluation_id,
            policy_version: &self.policy_version,
            policy_revision: self.policy_revision,
            reason_code: &self.reason_code,
            reason_message: &self.reason_message,
            reasons: &self.reasons,
            expires_at_ms: self.expires_at_ms,
            constraints: &self.constraints,
            audit_ref: &self.audit_ref,
            request_hash: &self.request_hash,
        })
    }

    /// Signe la réponse v1.1 en place avec [`GUARD_EVALUATE_RESPONSE_V1_1_HMAC_DOMAIN`].
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si la clé est vide ou JCS échoue.
    pub fn sign_hmac(&mut self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        let tag =
            hmac_sha256_hex_with_domain(key, GUARD_EVALUATE_RESPONSE_V1_1_HMAC_DOMAIN, &canonical)?;
        self.signature_sha256 = Some(tag);
        Ok(())
    }

    /// Vérifie la signature HMAC-SHA256 v1.1 avec séparation de domaine en temps constant.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::Unauthorized`] si la signature est absente ou invalide.
    pub fn verify_hmac(&self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        verify_signed_payload(
            key,
            GUARD_EVALUATE_RESPONSE_V1_1_HMAC_DOMAIN,
            &canonical,
            self.signature_sha256.as_deref(),
        )
    }

    /// Désérialise strictement une réponse JSON `v1.1` (zéro champ inconnu ou clé dupliquée).
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::MalformedResponse`] si le JSON est invalide.
    pub fn parse_strict(json_str: &str) -> Result<Self, GuardAdapterError> {
        parse_strict_dto("évaluation v1.1", json_str)
    }
}

/// Bloc capacités partagé embarqué dans [`GuardHealthResponseV1_1`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Closed wire DTO mirrors guard-v1 capabilities block embedded in health v1.1"
)]
pub struct GuardCapabilitiesBodyV1 {
    /// Version de protocole `GuardPort` annoncée (`unleash.guard_port.v1`).
    pub protocol_version: String,
    /// Liste des versions de contrat HTTP prises en charge.
    pub contract_versions: Vec<String>,
    /// Identifiants de profils de mapping connus du service.
    pub mapping_profiles: Vec<String>,
    /// Profil de mapping appliqué par défaut côté garde.
    pub default_mapping_profile: String,
    /// Support de `POST /v1/revocations` et `GET /v1/revocations/{id}`.
    pub supports_revocation: bool,
    /// Support de `SuspendSubject`/`ResumeSubject` distants.
    pub supports_suspend_resume: bool,
    /// Support de l'exécution déléguée (`ExecuteAuthorizedAction`).
    pub supports_execute_authorized_action: bool,
    /// Support de la résolution d'approbation Phase 2 à distance.
    pub supports_remote_approval: bool,
    /// Support d'écriture distante de politique.
    pub supports_remote_policy_write: bool,
    /// Support de `GET /v1/policy/summary`.
    pub supports_policy_summary: bool,
    /// Support de `GET /v1/audit/{audit_ref}`.
    pub supports_audit_reference: bool,
    /// Noms des types d'obligations compris par le service.
    pub supported_obligations: Vec<String>,
    /// Classes d'effets prises en charge par le service.
    pub supported_effect_classes: Vec<String>,
    /// Délai maximal toléré en millisecondes.
    pub max_timeout_ms: u64,
    /// Délai recommandé en millisecondes.
    pub recommended_timeout_ms: u64,
}

#[derive(Serialize)]
struct CanonicalHealthResponseV1_1Payload<'a> {
    schema_version: &'a str,
    status: WireHealthStatus,
    contract_version: &'a str,
    policy_version: &'a str,
    policy_revision: u64,
    policy_digest: &'a str,
    capabilities: &'a GuardCapabilitiesBodyV1,
    checked_at_ms: i64,
}

/// Réponse JSON fermée renvoyée par `GET /v1/health` sous `unleash.guard.v1.1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardHealthResponseV1_1 {
    /// Version de schéma de la réponse santé (`unleash.guard.v1.1`).
    pub schema_version: String,
    /// Statut de santé fermé.
    pub status: WireHealthStatus,
    /// Version de contrat supportée (`unleash.guard.v1.1`).
    pub contract_version: String,
    /// Version textuelle de politique côté garde.
    pub policy_version: String,
    /// Révision numérique de politique côté garde.
    pub policy_revision: u64,
    /// Empreinte canonique `sha256:...` de la politique active.
    pub policy_digest: String,
    /// Bloc capacités intégré à la sonde v1.1.
    pub capabilities: GuardCapabilitiesBodyV1,
    /// Horodatage UTC de la vérification en millisecondes.
    pub checked_at_ms: i64,
    /// Signature HMAC-SHA256 hexadécimale sur [`GUARD_HEALTH_RESPONSE_V1_1_HMAC_DOMAIN`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_sha256: Option<String>,
}

impl GuardHealthResponseV1_1 {
    /// Sérialise le payload canonique RFC 8785 (hors `signature_sha256`) soumis à HMAC-SHA256 v1.1.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si `serde_jcs` échoue.
    pub fn canonical_signing_bytes(&self) -> Result<Vec<u8>, GuardAdapterError> {
        jcs_bytes(&CanonicalHealthResponseV1_1Payload {
            schema_version: &self.schema_version,
            status: self.status,
            contract_version: &self.contract_version,
            policy_version: &self.policy_version,
            policy_revision: self.policy_revision,
            policy_digest: &self.policy_digest,
            capabilities: &self.capabilities,
            checked_at_ms: self.checked_at_ms,
        })
    }

    /// Signe la réponse santé v1.1 en place avec [`GUARD_HEALTH_RESPONSE_V1_1_HMAC_DOMAIN`].
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si la clé est vide ou JCS échoue.
    pub fn sign_hmac(&mut self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        let tag =
            hmac_sha256_hex_with_domain(key, GUARD_HEALTH_RESPONSE_V1_1_HMAC_DOMAIN, &canonical)?;
        self.signature_sha256 = Some(tag);
        Ok(())
    }

    /// Vérifie la signature HMAC-SHA256 canonique v1.1 de la réponse santé.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::Unauthorized`] si la signature est absente ou invalide.
    pub fn verify_hmac(&self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        verify_signed_payload(
            key,
            GUARD_HEALTH_RESPONSE_V1_1_HMAC_DOMAIN,
            &canonical,
            self.signature_sha256.as_deref(),
        )
    }

    /// Désérialise strictement une réponse santé JSON `v1.1`.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::MalformedResponse`] si le JSON est invalide.
    pub fn parse_strict(json_str: &str) -> Result<Self, GuardAdapterError> {
        parse_strict_dto("santé v1.1", json_str)
    }
}

fn jcs_bytes<T: Serialize>(payload: &T) -> Result<Vec<u8>, GuardAdapterError> {
    serde_jcs::to_vec(payload).map_err(|e| GuardAdapterError::CanonicalizationFailed {
        detail: e.to_string(),
    })
}

fn verify_signed_payload(
    key: &[u8],
    domain: &[u8],
    canonical: &[u8],
    signature: Option<&str>,
) -> Result<(), GuardAdapterError> {
    let Some(sig) = signature else {
        return Err(GuardAdapterError::Unauthorized {
            reason: String::from("signature HMAC-SHA256 manquante dans la réponse AI-Guard"),
        });
    };
    verify_hmac_sha256_hex_with_domain(key, domain, canonical, sig)
}

fn parse_strict_dto<T: serde::de::DeserializeOwned>(
    label: &str,
    json_str: &str,
) -> Result<T, GuardAdapterError> {
    from_json_str_strict(json_str).map_err(|e| GuardAdapterError::MalformedResponse {
        detail: format!("réponse {label} JSON invalide : {e}"),
    })
}

#[derive(Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Canonical JCS projection matches WireCapabilitiesResponse wire schema"
)]
struct CanonicalCapabilitiesPayload<'a> {
    schema_version: &'a str,
    protocol_version: &'a str,
    contract_versions: &'a [String],
    mapping_profiles: &'a [String],
    default_mapping_profile: &'a str,
    supports_revocation: bool,
    supports_suspend_resume: bool,
    supports_execute_authorized_action: bool,
    supports_remote_approval: bool,
    supports_remote_policy_write: bool,
    supports_policy_summary: bool,
    supports_audit_reference: bool,
    supported_obligations: &'a [String],
    supported_effect_classes: &'a [String],
    max_timeout_ms: u64,
    recommended_timeout_ms: u64,
    checked_at_ms: i64,
}

/// Réponse JSON fermée renvoyée par `GET /v1/capabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Closed wire DTO mirrors guard-v1-capabilities schema capability flags"
)]
pub struct WireCapabilitiesResponse {
    /// Version de schéma de la réponse (`unleash.guard.v1`).
    pub schema_version: String,
    /// Version de protocole `GuardPort` annoncée (`unleash.guard_port.v1`).
    pub protocol_version: String,
    /// Liste des versions de contrat HTTP prises en charge.
    pub contract_versions: Vec<String>,
    /// Identifiants de profils de mapping connus du service.
    pub mapping_profiles: Vec<String>,
    /// Profil de mapping appliqué par défaut côté garde.
    pub default_mapping_profile: String,
    /// Support de `POST /v1/revocations` et `GET /v1/revocations/{id}`.
    pub supports_revocation: bool,
    /// Support de `SuspendSubject`/`ResumeSubject` distants.
    pub supports_suspend_resume: bool,
    /// Support de l'exécution déléguée (`ExecuteAuthorizedAction`).
    pub supports_execute_authorized_action: bool,
    /// Support de la résolution d'approbation Phase 2 à distance.
    pub supports_remote_approval: bool,
    /// Support d'écriture distante de politique.
    pub supports_remote_policy_write: bool,
    /// Support de `GET /v1/policy/summary`.
    pub supports_policy_summary: bool,
    /// Support de `GET /v1/audit/{audit_ref}`.
    pub supports_audit_reference: bool,
    /// Noms des types d'obligations compris par le service.
    pub supported_obligations: Vec<String>,
    /// Classes d'effets prises en charge par le service.
    pub supported_effect_classes: Vec<String>,
    /// Délai maximal toléré en millisecondes.
    pub max_timeout_ms: u64,
    /// Délai recommandé en millisecondes.
    pub recommended_timeout_ms: u64,
    /// Horodatage UTC de la réponse en millisecondes.
    pub checked_at_ms: i64,
    /// Signature HMAC-SHA256 hexadécimale optionnelle sur [`GUARD_CAPABILITIES_RESPONSE_HMAC_DOMAIN`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_sha256: Option<String>,
}

impl WireCapabilitiesResponse {
    /// Sérialise le payload canonique RFC 8785 (hors `signature_sha256`).
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si `serde_jcs` échoue.
    pub fn canonical_signing_bytes(&self) -> Result<Vec<u8>, GuardAdapterError> {
        jcs_bytes(&CanonicalCapabilitiesPayload {
            schema_version: &self.schema_version,
            protocol_version: &self.protocol_version,
            contract_versions: &self.contract_versions,
            mapping_profiles: &self.mapping_profiles,
            default_mapping_profile: &self.default_mapping_profile,
            supports_revocation: self.supports_revocation,
            supports_suspend_resume: self.supports_suspend_resume,
            supports_execute_authorized_action: self.supports_execute_authorized_action,
            supports_remote_approval: self.supports_remote_approval,
            supports_remote_policy_write: self.supports_remote_policy_write,
            supports_policy_summary: self.supports_policy_summary,
            supports_audit_reference: self.supports_audit_reference,
            supported_obligations: &self.supported_obligations,
            supported_effect_classes: &self.supported_effect_classes,
            max_timeout_ms: self.max_timeout_ms,
            recommended_timeout_ms: self.recommended_timeout_ms,
            checked_at_ms: self.checked_at_ms,
        })
    }

    /// Signe la réponse en place avec [`GUARD_CAPABILITIES_RESPONSE_HMAC_DOMAIN`].
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si la clé est vide ou JCS échoue.
    pub fn sign_hmac(&mut self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        let tag =
            hmac_sha256_hex_with_domain(key, GUARD_CAPABILITIES_RESPONSE_HMAC_DOMAIN, &canonical)?;
        self.signature_sha256 = Some(tag);
        Ok(())
    }

    /// Vérifie la signature HMAC-SHA256 canonique en temps constant.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::Unauthorized`] si la signature est absente ou invalide.
    pub fn verify_hmac(&self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        verify_signed_payload(
            key,
            GUARD_CAPABILITIES_RESPONSE_HMAC_DOMAIN,
            &canonical,
            self.signature_sha256.as_deref(),
        )
    }

    /// Désérialise strictement une réponse JSON `capabilities` (zéro champ inconnu ou clé dupliquée).
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::MalformedResponse`] si le JSON est invalide.
    pub fn parse_strict(json_str: &str) -> Result<Self, GuardAdapterError> {
        parse_strict_dto("capabilities", json_str)
    }
}

/// Dérive `(subject_kind, subject_key)` attendus par `POST /v1/revocations` depuis une clé canonique Unleash.
///
/// # Errors
/// Retourne [`GuardAdapterError::InvalidRequest`] si le préfixe ou la version du sujet est invalide.
pub fn parse_revocation_subject(
    subject_key: &str,
) -> Result<(&'static str, &str), GuardAdapterError> {
    validate_non_empty_wire_field("subject_key", subject_key, MAX_WIRE_STR_LEN)?;
    let (kind, rest) = if let Some(rest) = subject_key.strip_prefix("agent:") {
        ("agent", rest)
    } else if let Some(rest) = subject_key.strip_prefix("invocation:") {
        ("invocation", rest)
    } else if let Some(rest) = subject_key.strip_prefix("replay_worker:") {
        ("replay_worker", rest)
    } else if let Some(rest) = subject_key.strip_prefix("principal:") {
        ("principal", rest)
    } else if let Some(rest) = subject_key.strip_prefix("role:") {
        ("role_version", rest)
    } else if let Some(rest) = subject_key.strip_prefix("skill:") {
        ("skill_version", rest)
    } else if let Some(rest) = subject_key.strip_prefix("control_plane:") {
        ("control_plane", rest)
    } else {
        return Err(GuardAdapterError::InvalidRequest {
            reason: String::from("préfixe subject_key non reconnu pour /v1/revocations"),
        });
    };

    if rest.trim().is_empty() {
        return Err(GuardAdapterError::InvalidRequest {
            reason: String::from("identifiant suffixe de subject_key vide"),
        });
    }
    if matches!(kind, "role_version" | "skill_version") {
        let Some((id, ver)) = rest.rsplit_once('@') else {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("subject_key versionné doit respecter '<id>@<version>'"),
            });
        };
        if id.trim().is_empty()
            || !ver
                .parse::<u64>()
                .is_ok_and(|v| v >= 1 && v.to_string() == ver)
        {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("version de subject_key invalide (entier >= 1 requis)"),
            });
        }
    }
    Ok((kind, subject_key))
}

/// Requête JSON canonique envoyée à `POST /v1/revocations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireRevocationRequest {
    /// Version de schéma (`unleash.guard.v1`).
    pub schema_version: String,
    /// Identifiant unique de requête.
    pub request_id: String,
    /// Identifiant idempotent de la révocation.
    pub revocation_id: String,
    /// Catégorie révocable fermée (`agent`, `invocation`, `replay_worker`, `principal`, `role_version`, `skill_version`, `control_plane`).
    pub subject_kind: String,
    /// Clé canonique du sujet (`<prefix>:<id>` ou `<role|skill>:<id>@<ver>`).
    pub subject_key: String,
    /// Portée de révocation (`"global"` ou `"project"`).
    pub scope: String,
    /// Identifiant de projet (`None` / `null` si portée `"global"`).
    #[serde(default)]
    pub project_id: Option<String>,
    /// Motif administratif sans secret.
    pub reason: String,
    /// Révision locale strictement positive.
    pub revision: u64,
    /// Acteur administratif ordonnant la révocation.
    pub actor_id: String,
}

impl WireRevocationRequest {
    /// Projette et valide une [`GuardSubjectActionRequest`] en requête wire fermée `POST /v1/revocations`.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si un champ est invalide, hors plage I-JSON ou porteur d'un secret.
    pub fn from_broker_request(
        request: &GuardSubjectActionRequest,
        schema_version: &str,
        request_id: String,
        revocation_id: String,
        default_actor_id: &str,
    ) -> Result<Self, GuardAdapterError> {
        let (subject_kind, _) = parse_revocation_subject(&request.subject_key)?;
        let (scope, project_id) = match request.project_id {
            None => (String::from("global"), None),
            Some(pid) => (String::from("project"), Some(pid.to_string())),
        };
        let actor_id = request
            .actor_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_actor_id)
            .to_owned();
        let req = Self {
            schema_version: schema_version.to_owned(),
            request_id,
            revocation_id,
            subject_kind: subject_kind.to_owned(),
            subject_key: request.subject_key.clone(),
            scope,
            project_id,
            reason: request.reason.clone(),
            revision: request.revision.as_u64(),
            actor_id,
        };
        req.validate()?;
        Ok(req)
    }

    /// Valide tous les champs, bornes et absences de secret avant envoi réseau.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::InvalidRequest`] ou [`GuardAdapterError::SensitiveAttributeRejected`].
    pub fn validate(&self) -> Result<(), GuardAdapterError> {
        validate_non_empty_wire_field("schema_version", &self.schema_version, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field("request_id", &self.request_id, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field("revocation_id", &self.revocation_id, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field("subject_kind", &self.subject_kind, 64)?;
        validate_non_empty_wire_field("reason", &self.reason, MAX_WIRE_STR_LEN)?;
        validate_non_empty_wire_field("actor_id", &self.actor_id, MAX_ACTOR_ID_LEN)?;

        let (expected_kind, _) = parse_revocation_subject(&self.subject_key)?;
        if self.subject_kind != expected_kind {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("subject_kind incompatible avec subject_key"),
            });
        }
        match (self.scope.as_str(), self.project_id.as_deref()) {
            ("global", None) => {}
            ("project", Some(pid)) => {
                validate_non_empty_wire_field("project_id", pid, MAX_ACTOR_ID_LEN)?;
                check_no_sensitive_text("project_id", pid)?;
            }
            _ => {
                return Err(GuardAdapterError::InvalidRequest {
                    reason: String::from("combinaison scope/project_id invalide pour révocation"),
                });
            }
        }
        if self.revision < 1 || self.revision > MAX_SAFE_JSON_INTEGER {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("revision de révocation doit appartenir à 1..=2^53-1"),
            });
        }
        check_no_sensitive_text("revocation_id", &self.revocation_id)?;
        check_no_sensitive_text("subject_key", &self.subject_key)?;
        check_no_sensitive_text("reason", &self.reason)?;
        check_no_sensitive_text("actor_id", &self.actor_id)?;
        Ok(())
    }
}

/// Statut d'audit optionnel d'une réponse de révocation (`HYP-SYS-022/073`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireRevocationAuditStatus {
    /// La révocation est appliquée immédiatement mais l'écriture d'audit durable est différée.
    Unavailable,
}

fn deserialize_non_null_revocation_audit<'de, D>(
    deserializer: D,
) -> Result<Option<WireRevocationAuditStatus>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    WireRevocationAuditStatus::deserialize(deserializer).map(Some)
}

#[derive(Serialize)]
struct CanonicalRevocationPayload<'a> {
    schema_version: &'a str,
    request_id: &'a str,
    revocation_id: &'a str,
    remote_ref: &'a str,
    status: &'a str,
    subject_kind: &'a str,
    subject_key: &'a str,
    scope: &'a str,
    project_id: &'a Option<String>,
    reason: &'a str,
    revision: u64,
    revoked_at_ms: i64,
    audit_ref: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    audit: Option<WireRevocationAuditStatus>,
}

/// Réponse JSON fermée renvoyée par `POST /v1/revocations` et `GET /v1/revocations/{revocation_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireRevocationResponse {
    /// Version de schéma de la réponse (`unleash.guard.v1`).
    pub schema_version: String,
    /// Identifiant de requête corrélé.
    pub request_id: String,
    /// Identifiant idempotent de la révocation.
    pub revocation_id: String,
    /// Référence distante côté AI-Guard.
    pub remote_ref: String,
    /// Statut de révocation (`"revoked"`).
    pub status: String,
    /// Catégorie du sujet révoqué.
    pub subject_kind: String,
    /// Clé canonique du sujet révoqué.
    pub subject_key: String,
    /// Portée (`"global"` ou `"project"`).
    pub scope: String,
    /// Identifiant de projet (sérialisé `null` dans JCS si `"global"`).
    pub project_id: Option<String>,
    /// Motif tracé de révocation.
    pub reason: String,
    /// Révision de la révocation.
    pub revision: u64,
    /// Horodatage UTC de révocation en millisecondes.
    pub revoked_at_ms: i64,
    /// Référence d'audit associée côté garde.
    pub audit_ref: String,
    /// Statut d'audit durable différé (`"unavailable"` uniquement ; absent au nominal, `null` refusé).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_non_null_revocation_audit"
    )]
    pub audit: Option<WireRevocationAuditStatus>,
    /// Signature HMAC-SHA256 hexadécimale sur [`GUARD_REVOCATION_RESPONSE_HMAC_DOMAIN`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_sha256: Option<String>,
}

impl WireRevocationResponse {
    /// Indique si la garde signale un audit durable différé (`audit: "unavailable"`).
    #[must_use]
    pub const fn is_audit_deferred(&self) -> bool {
        matches!(self.audit, Some(WireRevocationAuditStatus::Unavailable))
    }

    /// Sérialise le payload canonique RFC 8785 (hors `signature_sha256`).
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si `serde_jcs` échoue.
    pub fn canonical_signing_bytes(&self) -> Result<Vec<u8>, GuardAdapterError> {
        jcs_bytes(&CanonicalRevocationPayload {
            schema_version: &self.schema_version,
            request_id: &self.request_id,
            revocation_id: &self.revocation_id,
            remote_ref: &self.remote_ref,
            status: &self.status,
            subject_kind: &self.subject_kind,
            subject_key: &self.subject_key,
            scope: &self.scope,
            project_id: &self.project_id,
            reason: &self.reason,
            revision: self.revision,
            revoked_at_ms: self.revoked_at_ms,
            audit_ref: &self.audit_ref,
            audit: self.audit,
        })
    }

    /// Signe la réponse en place avec [`GUARD_REVOCATION_RESPONSE_HMAC_DOMAIN`].
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si la clé est vide ou JCS échoue.
    pub fn sign_hmac(&mut self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        let tag =
            hmac_sha256_hex_with_domain(key, GUARD_REVOCATION_RESPONSE_HMAC_DOMAIN, &canonical)?;
        self.signature_sha256 = Some(tag);
        Ok(())
    }

    /// Vérifie la signature HMAC-SHA256 canonique en temps constant.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::Unauthorized`] si la signature est absente ou invalide.
    pub fn verify_hmac(&self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        verify_signed_payload(
            key,
            GUARD_REVOCATION_RESPONSE_HMAC_DOMAIN,
            &canonical,
            self.signature_sha256.as_deref(),
        )
    }

    /// Désérialise strictement une réponse JSON `revocation`.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::MalformedResponse`] si le JSON est invalide.
    pub fn parse_strict(json_str: &str) -> Result<Self, GuardAdapterError> {
        parse_strict_dto("révocation", json_str)
    }
}

#[derive(Serialize)]
struct CanonicalPolicySummaryPayload<'a> {
    schema_version: &'a str,
    policy_version: &'a str,
    policy_revision: u64,
    policy_digest: &'a str,
    profile: &'a str,
    remote_write_supported: bool,
    external_admin_url: &'a Option<String>,
    summary: &'a str,
    jev_enabled: bool,
    active_revocations_count: u64,
    checked_at_ms: i64,
}

/// Réponse JSON fermée renvoyée par `GET /v1/policy/summary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WirePolicySummaryResponse {
    /// Version de schéma de la réponse.
    pub schema_version: String,
    /// Version textuelle de politique.
    pub policy_version: String,
    /// Révision numérique de politique.
    pub policy_revision: u64,
    /// Empreinte `sha256:...` de la politique active.
    pub policy_digest: String,
    /// Profil d'évaluation actif (`strict`, `review`, `permissive`).
    pub profile: String,
    /// Indique si les écritures distantes de politique sont supportées.
    pub remote_write_supported: bool,
    /// URL d'administration externe optionnelle (sérialisée `null` dans JCS si absente).
    pub external_admin_url: Option<String>,
    /// Résumé lisible sans secret.
    pub summary: String,
    /// Indique si l'arbitre Jev est actif.
    pub jev_enabled: bool,
    /// Nombre de révocations actives côté garde.
    pub active_revocations_count: u64,
    /// Horodatage UTC de la lecture en millisecondes.
    pub checked_at_ms: i64,
    /// Signature HMAC-SHA256 hexadécimale sur [`GUARD_POLICY_SUMMARY_RESPONSE_HMAC_DOMAIN`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_sha256: Option<String>,
}

impl WirePolicySummaryResponse {
    /// Sérialise le payload canonique RFC 8785 (hors `signature_sha256`).
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si `serde_jcs` échoue.
    pub fn canonical_signing_bytes(&self) -> Result<Vec<u8>, GuardAdapterError> {
        jcs_bytes(&CanonicalPolicySummaryPayload {
            schema_version: &self.schema_version,
            policy_version: &self.policy_version,
            policy_revision: self.policy_revision,
            policy_digest: &self.policy_digest,
            profile: &self.profile,
            remote_write_supported: self.remote_write_supported,
            external_admin_url: &self.external_admin_url,
            summary: &self.summary,
            jev_enabled: self.jev_enabled,
            active_revocations_count: self.active_revocations_count,
            checked_at_ms: self.checked_at_ms,
        })
    }

    /// Signe la réponse en place avec [`GUARD_POLICY_SUMMARY_RESPONSE_HMAC_DOMAIN`].
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si la clé est vide ou JCS échoue.
    pub fn sign_hmac(&mut self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        let tag = hmac_sha256_hex_with_domain(
            key,
            GUARD_POLICY_SUMMARY_RESPONSE_HMAC_DOMAIN,
            &canonical,
        )?;
        self.signature_sha256 = Some(tag);
        Ok(())
    }

    /// Vérifie la signature HMAC-SHA256 canonique en temps constant.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::Unauthorized`] si la signature est absente ou invalide.
    pub fn verify_hmac(&self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        verify_signed_payload(
            key,
            GUARD_POLICY_SUMMARY_RESPONSE_HMAC_DOMAIN,
            &canonical,
            self.signature_sha256.as_deref(),
        )
    }

    /// Désérialise strictement une réponse JSON `policy/summary`.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::MalformedResponse`] si le JSON est invalide.
    pub fn parse_strict(json_str: &str) -> Result<Self, GuardAdapterError> {
        parse_strict_dto("policy_summary", json_str)
    }
}

#[derive(Serialize)]
struct CanonicalAuditReferencePayload<'a> {
    schema_version: &'a str,
    audit_id: &'a str,
    kind: &'a str,
    status: &'a str,
    observed_at_ms: i64,
    audit_seq: i64,
    audit_hash: &'a str,
    request_id: &'a str,
    evaluation_id: &'a Option<String>,
    revocation_id: &'a Option<String>,
    request_hash: &'a str,
    decision: Option<WireGuardDecision>,
    reason_code: &'a Option<String>,
    policy_version: &'a Option<String>,
    expires_at_ms: Option<i64>,
}

/// Réponse JSON fermée renvoyée par `GET /v1/audit/{audit_ref}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireAuditReferenceResponse {
    /// Version de schéma de la réponse.
    pub schema_version: String,
    /// Identifiant d'audit canonique (`audit:<tenant>:seq:<n>`).
    pub audit_id: String,
    /// Type d'événement (`"evaluate"` ou `"revocation"`).
    pub kind: String,
    /// Statut observé (`"committed"`, `"expired"`, `"superseded"`).
    pub status: String,
    /// Horodatage UTC d'observation en millisecondes.
    pub observed_at_ms: i64,
    /// Numéro de séquence dans le journal d'audit du garde.
    pub audit_seq: i64,
    /// Empreinte `sha256:...` de l'entrée d'audit.
    pub audit_hash: String,
    /// Identifiant de requête corrélé.
    pub request_id: String,
    /// Identifiant d'évaluation si `kind == "evaluate"` (`null` sinon).
    pub evaluation_id: Option<String>,
    /// Identifiant de révocation si `kind == "revocation"` (`null` sinon).
    pub revocation_id: Option<String>,
    /// Empreinte canonique de la requête enregistrée.
    pub request_hash: String,
    /// Décision si `kind == "evaluate"` (`null` sinon).
    pub decision: Option<WireGuardDecision>,
    /// Code de raison si `kind == "evaluate"` (`null` sinon).
    pub reason_code: Option<String>,
    /// Version de politique si `kind == "evaluate"` (`null` sinon).
    pub policy_version: Option<String>,
    /// Expiration optionnelle en ms UTC (sérialisée `null` dans JCS si absente).
    pub expires_at_ms: Option<i64>,
    /// Signature HMAC-SHA256 hexadécimale sur [`GUARD_AUDIT_RESPONSE_HMAC_DOMAIN`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_sha256: Option<String>,
}

impl WireAuditReferenceResponse {
    /// Sérialise le payload canonique RFC 8785 (hors `signature_sha256`).
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si `serde_jcs` échoue.
    pub fn canonical_signing_bytes(&self) -> Result<Vec<u8>, GuardAdapterError> {
        jcs_bytes(&CanonicalAuditReferencePayload {
            schema_version: &self.schema_version,
            audit_id: &self.audit_id,
            kind: &self.kind,
            status: &self.status,
            observed_at_ms: self.observed_at_ms,
            audit_seq: self.audit_seq,
            audit_hash: &self.audit_hash,
            request_id: &self.request_id,
            evaluation_id: &self.evaluation_id,
            revocation_id: &self.revocation_id,
            request_hash: &self.request_hash,
            decision: self.decision,
            reason_code: &self.reason_code,
            policy_version: &self.policy_version,
            expires_at_ms: self.expires_at_ms,
        })
    }

    /// Signe la réponse en place avec [`GUARD_AUDIT_RESPONSE_HMAC_DOMAIN`].
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si la clé est vide ou JCS échoue.
    pub fn sign_hmac(&mut self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        let tag = hmac_sha256_hex_with_domain(key, GUARD_AUDIT_RESPONSE_HMAC_DOMAIN, &canonical)?;
        self.signature_sha256 = Some(tag);
        Ok(())
    }

    /// Vérifie la signature HMAC-SHA256 canonique en temps constant.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::Unauthorized`] si la signature est absente ou invalide.
    pub fn verify_hmac(&self, key: &[u8]) -> Result<(), GuardAdapterError> {
        let canonical = self.canonical_signing_bytes()?;
        verify_signed_payload(
            key,
            GUARD_AUDIT_RESPONSE_HMAC_DOMAIN,
            &canonical,
            self.signature_sha256.as_deref(),
        )
    }

    /// Désérialise strictement une réponse JSON `audit/{audit_ref}`.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::MalformedResponse`] si le JSON est invalide.
    pub fn parse_strict(json_str: &str) -> Result<Self, GuardAdapterError> {
        parse_strict_dto("audit_reference", json_str)
    }
}

/// Détail structuré d'une réponse d'erreur HTTP fermée renvoyée par AI-Guard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireGuardErrorDetail {
    /// Code d'erreur fermé (`IDEMPOTENCY_CONFLICT`, `APPROVAL_STATE_CONFLICT`, etc.).
    pub code: String,
    /// Message lisible sans secret.
    pub message: String,
    /// Indique si l'erreur est potentiellement retentable côté appelant.
    pub retryable: bool,
    /// Délai conseillé en secondes avant nouvelle soumission.
    pub retry_after_s: Option<u64>,
    /// Identifiant de corrélation éventuel.
    pub request_id: Option<String>,
    /// Référence d'audit éventuelle associée au refus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_ref: Option<String>,
    /// Hash canonique existant en cas de conflit d'idempotence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_request_hash: Option<String>,
}

/// Enveloppe JSON fermée des erreurs non-200 retournées par `/v1/*` (`guard-v1-error.schema.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireGuardErrorResponse {
    /// Version de schéma de l'enveloppe d'erreur.
    pub schema_version: String,
    /// Détail d'erreur fermé.
    pub error: WireGuardErrorDetail,
}

impl WireGuardErrorResponse {
    /// Désérialise strictement une enveloppe d'erreur JSON fermée.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::MalformedResponse`] si l'enveloppe ne respecte pas le schéma fermé.
    pub fn parse_strict(json_str: &str) -> Result<Self, GuardAdapterError> {
        parse_strict_dto("error", json_str)
    }
}

fn format_target_scope(req: &BrokerGuardEvaluateRequest) -> String {
    let scope_prefix = req
        .project_id
        .map_or_else(|| String::from("global"), |pid| format!("project:{pid}"));
    format!(
        "{scope_prefix}|scope_rev:{}|policy_rev:{}",
        req.scope_revision.as_u64(),
        req.policy_revision.as_u64()
    )
}

fn compute_policy_digest(
    req: &BrokerGuardEvaluateRequest,
    mapping_profile_id: &str,
) -> Result<String, GuardAdapterError> {
    canonical_sha256(&serde_json::json!({
        "policy_revision": req.policy_revision.as_u64(),
        "scope_revision": req.scope_revision.as_u64(),
        "mapping_profile_id": mapping_profile_id,
        "isolation_requirements": req.isolation_requirements,
    }))
    .map_err(|e| GuardAdapterError::CanonicalizationFailed {
        detail: e.to_string(),
    })
    .map(|digest| digest.as_prefixed_str())
}

const fn subject_kind_wire_str(kind: SubjectKind) -> &'static str {
    match kind {
        SubjectKind::Invocation => "invocation",
        SubjectKind::Replay => "replay",
        SubjectKind::ControlPlane => "control_plane",
    }
}

const fn isolation_capability_wire_str(cap: IsolationCapability) -> &'static str {
    match cap {
        IsolationCapability::FilesystemWriteScoping => "filesystem_write_scoping",
        IsolationCapability::ForbiddenPathsReadDeny => "forbidden_paths_read_deny",
        IsolationCapability::NetworkEgressProxyOnly => "network_egress_proxy_only",
        IsolationCapability::CleanEnvironment => "clean_environment",
        IsolationCapability::SubprocessInheritance => "subprocess_inheritance",
    }
}

fn is_v1_1_subject_attr_key(key: &str) -> bool {
    matches!(
        key,
        "subject"
            | "subject_kind"
            | "canonical_key"
            | "principal_id"
            | "cause_ref"
            | "invocation_id"
            | "attempt_id"
            | "replay_worker_id"
            | "agent_id"
            | "mission_id"
            | "role_id"
            | "role_version"
    )
}

fn validate_subject_snapshot_consistency(
    subject: &GuardSubjectSnapshot,
) -> Result<(), GuardAdapterError> {
    match subject.kind {
        SubjectKind::Invocation => {
            if subject.replay_worker_id.is_some() {
                return Err(GuardAdapterError::InvalidRequest {
                    reason: String::from("un sujet Invocation ne peut pas porter replay_worker_id"),
                });
            }
        }
        SubjectKind::Replay => {
            if subject.agent_id.is_some()
                || subject.invocation_id.is_some()
                || subject.attempt_id.is_some()
            {
                return Err(GuardAdapterError::InvalidRequest {
                    reason: String::from(
                        "un sujet Replay ne doit pas porter agent_id, invocation_id ni attempt_id",
                    ),
                });
            }
        }
        SubjectKind::ControlPlane => {
            if subject.agent_id.is_some()
                || subject.invocation_id.is_some()
                || subject.attempt_id.is_some()
                || subject.replay_worker_id.is_some()
            {
                return Err(GuardAdapterError::InvalidRequest {
                    reason: String::from(
                        "un sujet ControlPlane ne doit pas porter agent_id, invocation_id, attempt_id ni replay_worker_id",
                    ),
                });
            }
        }
    }
    if let Some(role) = &subject.role_version
        && (role.role_id.trim().is_empty() || role.version == 0)
    {
        return Err(GuardAdapterError::InvalidRequest {
            reason: String::from("role_version exige un role_id non vide et une version > 0"),
        });
    }
    Ok(())
}

fn project_subject_attributes(
    subject: &GuardSubjectSnapshot,
    attributes: &mut BTreeMap<String, String>,
) -> Result<(), GuardAdapterError> {
    validate_subject_snapshot_consistency(subject)?;
    attributes.insert(
        String::from("subject_kind"),
        subject_kind_wire_str(subject.kind).to_owned(),
    );
    attributes.insert(
        String::from("principal_id"),
        subject.principal_id.as_str().to_owned(),
    );
    attributes.insert(String::from("cause_ref"), subject.cause_ref.clone());

    match subject.kind {
        SubjectKind::Invocation => {
            if let Some(invocation_id) = subject.invocation_id {
                attributes.insert(String::from("invocation_id"), invocation_id.to_string());
            }
            if let Some(attempt_id) = subject.attempt_id {
                attributes.insert(String::from("attempt_id"), attempt_id.to_string());
            }
            if let Some(agent_id) = subject.agent_id {
                attributes.insert(String::from("agent_id"), agent_id.to_string());
            }
        }
        SubjectKind::Replay => {
            if let Some(replay_worker_id) = subject.replay_worker_id {
                attributes.insert(
                    String::from("replay_worker_id"),
                    replay_worker_id.to_string(),
                );
            }
        }
        SubjectKind::ControlPlane => {}
    }
    if let Some(mission_id) = subject.mission_id {
        attributes.insert(String::from("mission_id"), mission_id.to_string());
    }
    if let Some(role) = &subject.role_version {
        attributes.insert(String::from("role_id"), role.role_id.clone());
        attributes.insert(String::from("role_version"), role.version.to_string());
    }
    if let Some(skill) = &subject.skill_version {
        if skill.skill_id.trim().is_empty() || skill.version == 0 {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("skill_version exige un skill_id non vide et une version > 0"),
            });
        }
        attributes.insert(String::from("skill_id"), skill.skill_id.clone());
        attributes.insert(String::from("skill_version"), skill.version.to_string());
    }
    Ok(())
}

fn project_data_workspace_attributes(
    data_workspace_id: Option<&str>,
    data_workspace_slug: Option<&str>,
    attributes: &mut BTreeMap<String, String>,
) -> Result<(), GuardAdapterError> {
    if let Some(ws_id) = data_workspace_id {
        let trimmed = ws_id.trim();
        let parsed =
            uuid::Uuid::parse_str(trimmed).map_err(|_| GuardAdapterError::InvalidRequest {
                reason: String::from("data_workspace_id doit être un UUID canonique valide"),
            })?;
        if parsed.is_nil() {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("data_workspace_id ne doit pas être un UUID nul"),
            });
        }
        attributes.insert(
            String::from("data_workspace_id"),
            parsed.hyphenated().to_string(),
        );
    }
    if let Some(slug) = data_workspace_slug {
        let trimmed = slug.trim();
        validate_non_empty_wire_field("data_workspace_slug", trimmed, 64)?;
        check_no_sensitive_text("data_workspace_slug", trimmed)?;
        attributes.insert(String::from("data_workspace_slug"), trimmed.to_owned());
    }
    Ok(())
}

fn project_approval_resolution_attributes(
    request_previous_eval_id: Option<&str>,
    approval_opt: Option<&GuardApprovalResolution>,
    attributes: &mut BTreeMap<String, String>,
) -> Result<(), GuardAdapterError> {
    let Some(approval) = approval_opt else {
        return Ok(());
    };
    if let Some(req_prev) = request_previous_eval_id
        && req_prev != approval.previous_evaluation_id
    {
        return Err(GuardAdapterError::InvalidRequest {
            reason: String::from(
                "previous_evaluation_id discordant entre GuardEvaluateRequest et approval_resolution",
            ),
        });
    }
    validate_non_empty_wire_field(
        "previous_evaluation_id",
        &approval.previous_evaluation_id,
        MAX_WIRE_STR_LEN,
    )?;
    validate_non_empty_wire_field("approval_id", &approval.approval_id, MAX_WIRE_STR_LEN)?;
    validate_non_empty_wire_field(
        "approval_actor_id",
        approval.actor_id.as_str(),
        MAX_WIRE_STR_LEN,
    )?;
    if approval.decided_at_ms.as_i64() <= 0 {
        return Err(GuardAdapterError::InvalidRequest {
            reason: String::from("approval_decided_at_ms doit être > 0"),
        });
    }
    let approval_digest = approval.approval_digest.as_prefixed_str();
    validate_non_empty_wire_field("approval_digest", &approval_digest, MAX_WIRE_STR_LEN)?;

    attributes.insert(
        String::from("previous_evaluation_id"),
        approval.previous_evaluation_id.clone(),
    );
    attributes.insert(String::from("approval_id"), approval.approval_id.clone());
    attributes.insert(
        String::from("approval_decision"),
        approval.decision.as_wire_str().to_owned(),
    );
    attributes.insert(
        String::from("approval_actor_id"),
        approval.actor_id.as_str().to_owned(),
    );
    attributes.insert(String::from("approval_digest"), approval_digest);
    attributes.insert(
        String::from("approval_decided_at_ms"),
        approval.decided_at_ms.as_i64().to_string(),
    );
    if let Some(note) = &approval.note {
        check_no_sensitive_text("approval_note", note)?;
        if !note.trim().is_empty() {
            validate_non_empty_wire_field("approval_note", note, MAX_ATTRIBUTE_VALUE_LEN)?;
            attributes.insert(String::from("approval_note"), note.clone());
        }
    }
    Ok(())
}

fn validate_non_empty_wire_field(
    field: &str,
    value: &str,
    max_len: usize,
) -> Result<(), GuardAdapterError> {
    if value.trim().is_empty() {
        return Err(GuardAdapterError::InvalidRequest {
            reason: format!("champ '{field}' vide"),
        });
    }
    if value.len() > max_len {
        return Err(GuardAdapterError::InvalidRequest {
            reason: format!("champ '{field}' dépasse {max_len} octets"),
        });
    }
    if value.chars().any(char::is_control) {
        return Err(GuardAdapterError::InvalidRequest {
            reason: format!("caractère de contrôle interdit dans '{field}'"),
        });
    }
    Ok(())
}

/// Découpe un identifiant en jetons minuscules sur les séparateurs ET les frontières `camelCase`.
fn split_identifier_tokens(key: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = key.chars().collect();

    for (idx, &ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            if !current.is_empty() {
                tokens.push(core::mem::take(&mut current));
            }
            continue;
        }
        let prev = idx.checked_sub(1).and_then(|i| chars.get(i)).copied();
        let next = chars.get(idx + 1).copied();
        let camel_boundary = if ch.is_ascii_uppercase() {
            prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
                || (prev.is_some_and(|p| p.is_ascii_uppercase())
                    && next.is_some_and(|n| n.is_ascii_lowercase()))
        } else {
            false
        };
        if camel_boundary && !current.is_empty() {
            tokens.push(core::mem::take(&mut current));
        }
        current.push(ch.to_ascii_lowercase());
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn is_forbidden_attribute_key(key: &str) -> bool {
    let tokens = split_identifier_tokens(key);
    if tokens.is_empty() {
        return false;
    }

    let single_forbidden = tokens.iter().any(|tok| {
        matches!(
            tok.as_str(),
            "secret"
                | "secrets"
                | "password"
                | "passwd"
                | "passphrase"
                | "pwd"
                | "token"
                | "tokens"
                | "bearer"
                | "jwt"
                | "oauth"
                | "authorization"
                | "cookie"
                | "cookies"
                | "credential"
                | "credentials"
                | "apikey"
        )
    });
    if single_forbidden {
        return true;
    }

    if tokens.len() == 1 && tokens.first().is_some_and(|t| t == "auth") {
        return true;
    }

    tokens.windows(2).any(|pair| {
        let Some(left) = pair.first().map(String::as_str) else {
            return false;
        };
        let Some(right) = pair.get(1).map(String::as_str) else {
            return false;
        };
        (right == "key"
            && matches!(
                left,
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
            ))
            || matches!(
                (left, right),
                ("auth", "header") | ("bearer" | "o", "auth") | ("set", "cookie")
            )
    })
}

fn has_token_marker(haystack: &str, prefix: &str) -> bool {
    let mut search_from = 0_usize;
    while let Some(rel_idx) = haystack.get(search_from..).and_then(|s| s.find(prefix)) {
        let abs_idx = search_from + rel_idx;
        let boundary_ok = abs_idx == 0
            || haystack
                .as_bytes()
                .get(abs_idx - 1)
                .is_some_and(|b| !b.is_ascii_alphanumeric());
        if boundary_ok {
            return true;
        }
        search_from = abs_idx + prefix.len();
    }
    false
}

fn has_auth_scheme_marker(lower_haystack: &str, scheme: &str) -> bool {
    let mut search_from = 0_usize;
    while let Some(rel_idx) = lower_haystack
        .get(search_from..)
        .and_then(|s| s.find(scheme))
    {
        let abs_idx = search_from + rel_idx;
        let before_ok = abs_idx == 0
            || lower_haystack
                .as_bytes()
                .get(abs_idx - 1)
                .is_some_and(|b| !b.is_ascii_alphanumeric());
        let after_idx = abs_idx + scheme.len();
        let after_ok = lower_haystack
            .as_bytes()
            .get(after_idx)
            .is_some_and(u8::is_ascii_whitespace);
        if before_ok && after_ok {
            return true;
        }
        search_from = after_idx;
    }
    false
}

fn has_key_value_secret_marker(value: &str) -> bool {
    for (idx, ch) in value.char_indices() {
        if ch != '=' && ch != ':' {
            continue;
        }
        let Some(before) = value.get(..idx) else {
            continue;
        };
        let trimmed_before = before.trim_end_matches([' ', '\t', '"', '\'']);
        let start = trimmed_before
            .char_indices()
            .rfind(|&(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
            .map_or(0, |(pos, c)| pos + c.len_utf8());
        if let Some(candidate) = trimmed_before.get(start..)
            && !candidate.is_empty()
            && is_forbidden_attribute_key(candidate)
        {
            return true;
        }
    }
    false
}

fn has_embedded_url_userinfo(value: &str) -> bool {
    let mut search_from = 0_usize;
    while let Some(rel) = value.get(search_from..).and_then(|s| s.find("://")) {
        let after = search_from + rel + 3;
        if let Some(rest) = value.get(after..) {
            let authority_end = rest
                .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
                .unwrap_or(rest.len());
            if let Some(auth) = rest.get(..authority_end)
                && auth.contains('@')
            {
                return true;
            }
        }
        search_from = after;
    }
    false
}

fn inspect_json_value_for_secrets(
    field: &str,
    val: &serde_json::Value,
    depth: usize,
) -> Result<(), GuardAdapterError> {
    if depth > MAX_JSON_INSPECT_DEPTH {
        return Err(GuardAdapterError::SensitiveAttributeRejected {
            field: field.to_owned(),
            reason: String::from("profondeur JSON excessive"),
        });
    }
    match val {
        serde_json::Value::String(s) => check_no_sensitive_text_inner(field, s, depth + 1),
        serde_json::Value::Array(items) => {
            for item in items {
                inspect_json_value_for_secrets(field, item, depth + 1)?;
            }
            Ok(())
        }
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                if is_forbidden_attribute_key(k) {
                    return Err(GuardAdapterError::SensitiveAttributeRejected {
                        field: field.to_owned(),
                        reason: String::from("clé JSON imbriquée sensible interdite"),
                    });
                }
                check_no_sensitive_text_inner(field, k, depth + 1)?;
                inspect_json_value_for_secrets(field, v, depth + 1)?;
            }
            Ok(())
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            Ok(())
        }
    }
}

fn check_no_sensitive_text_inner(
    field: &str,
    value: &str,
    depth: usize,
) -> Result<(), GuardAdapterError> {
    if value.len() > MAX_ATTRIBUTE_VALUE_LEN {
        return Err(GuardAdapterError::SensitiveAttributeRejected {
            field: field.to_owned(),
            reason: format!("valeur dépassant {MAX_ATTRIBUTE_VALUE_LEN} octets"),
        });
    }
    if value.chars().any(|c| c.is_control() && c != '\t') {
        return Err(GuardAdapterError::SensitiveAttributeRejected {
            field: field.to_owned(),
            reason: String::from("caractère de contrôle interdit"),
        });
    }
    if has_embedded_url_userinfo(value) {
        return Err(GuardAdapterError::SensitiveAttributeRejected {
            field: field.to_owned(),
            reason: String::from("identifiants URL imbriqués interdits"),
        });
    }

    let lower = value.to_ascii_lowercase();
    let has_sensitive_marker = has_auth_scheme_marker(&lower, "bearer")
        || has_auth_scheme_marker(&lower, "basic")
        || lower.contains("-----begin ")
        || lower.contains("unleash_dev_")
        || lower.contains("raw_secret")
        || lower.contains("os-secret:")
        || has_key_value_secret_marker(value)
        || has_token_marker(&lower, "sk-")
        || has_token_marker(&lower, "ghp_")
        || has_token_marker(&lower, "gho_")
        || has_token_marker(&lower, "ghu_")
        || has_token_marker(&lower, "ghs_")
        || has_token_marker(&lower, "ghr_")
        || has_token_marker(&lower, "github_pat_")
        || has_token_marker(&lower, "xoxb-")
        || has_token_marker(&lower, "xoxp-")
        || has_token_marker(&lower, "xoxa-")
        || has_token_marker(value, "AKIA")
        || has_token_marker(value, "AIza");

    if has_sensitive_marker {
        return Err(GuardAdapterError::SensitiveAttributeRejected {
            field: field.to_owned(),
            reason: String::from("marqueur de secret brut interdit détecté"),
        });
    }

    let trimmed = value.trim();
    if depth <= MAX_JSON_INSPECT_DEPTH
        && ((trimmed.starts_with('{') && trimmed.ends_with('}'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']')))
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        inspect_json_value_for_secrets(field, &parsed, depth + 1)?;
    }

    Ok(())
}

/// Vérifie qu'une chaîne transmise à AI-Guard ne porte aucun secret brut ni marqueur interdit.
///
/// # Errors
/// Retourne [`GuardAdapterError::SensitiveAttributeRejected`] sans révéler la valeur rejetée.
pub fn check_no_sensitive_text(field: &str, value: &str) -> Result<(), GuardAdapterError> {
    check_no_sensitive_text_inner(field, value, 0)
}

fn validate_attributes(attributes: &BTreeMap<String, String>) -> Result<(), GuardAdapterError> {
    if attributes.len() > MAX_ATTRIBUTE_COUNT {
        return Err(GuardAdapterError::SensitiveAttributeRejected {
            field: String::from("attributes"),
            reason: format!(
                "trop d'attributs ({} > {MAX_ATTRIBUTE_COUNT})",
                attributes.len()
            ),
        });
    }

    for (key, value) in attributes {
        if key.trim().is_empty()
            || key.len() > MAX_ATTRIBUTE_KEY_LEN
            || key.chars().any(char::is_control)
        {
            return Err(GuardAdapterError::SensitiveAttributeRejected {
                field: String::from("attribute_key"),
                reason: String::from("clé d'attribut vide, trop longue ou invalide"),
            });
        }
        if is_forbidden_attribute_key(key) {
            return Err(GuardAdapterError::SensitiveAttributeRejected {
                field: String::from("attribute_key"),
                reason: String::from("clé d'attribut sensible interdite"),
            });
        }
        check_no_sensitive_text("attribute_key", key)?;
        check_no_sensitive_text("attribute_value", value)?;
    }

    Ok(())
}

/// Filtre défensif refusant toute clé ou valeur d'attribut portant un secret ou marqueur interdit.
///
/// # Errors
/// Retourne [`GuardAdapterError::SensitiveAttributeRejected`] avant toute sérialisation.
pub fn sanitize_attributes(
    attributes: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, GuardAdapterError> {
    validate_attributes(attributes)?;
    Ok(attributes.clone())
}

/// Calcule les 32 octets du tag HMAC-SHA256 selon la RFC 2104 sans réutiliser la clé sur la pile.
///
/// # Errors
/// Retourne [`GuardAdapterError::CanonicalizationFailed`] si `key` est vide.
pub fn hmac_sha256_bytes(key: &[u8], message: &[u8]) -> Result<[u8; 32], GuardAdapterError> {
    const BLOCK_SIZE: usize = 64;
    if key.is_empty() {
        return Err(GuardAdapterError::CanonicalizationFailed {
            detail: String::from("clé HMAC vide refusée"),
        });
    }

    let mut k0 = Zeroizing::new([0_u8; BLOCK_SIZE]);
    if key.len() > BLOCK_SIZE {
        let hashed: Zeroizing<[u8; 32]> = Zeroizing::new(Sha256::digest(key).into());
        if let Some(dst) = k0.get_mut(..32) {
            dst.copy_from_slice(hashed.as_slice());
        }
    } else if let Some(dst) = k0.get_mut(..key.len()) {
        dst.copy_from_slice(key);
    }

    let mut ipad = Zeroizing::new([0x36_u8; BLOCK_SIZE]);
    let mut opad = Zeroizing::new([0x5c_u8; BLOCK_SIZE]);
    for ((ip, op), k) in ipad.iter_mut().zip(opad.iter_mut()).zip(k0.iter()) {
        *ip ^= *k;
        *op ^= *k;
    }

    let inner: Zeroizing<[u8; 32]> = Zeroizing::new(
        Sha256::new()
            .chain_update(ipad.as_slice())
            .chain_update(message)
            .finalize()
            .into(),
    );
    let outer: [u8; 32] = Sha256::new()
        .chain_update(opad.as_slice())
        .chain_update(inner.as_slice())
        .finalize()
        .into();

    Ok(outer)
}

/// Calcule le tag HMAC-SHA256 encodé en 64 caractères hexadécimaux minuscules.
///
/// # Errors
/// Retourne [`GuardAdapterError::CanonicalizationFailed`] si `key` est vide.
pub fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> Result<String, GuardAdapterError> {
    let tag = hmac_sha256_bytes(key, message)?;
    Ok(hex::encode(tag))
}

/// Calcule le tag HMAC-SHA256 hexadécimal sur `domain || message`.
///
/// # Errors
/// Retourne [`GuardAdapterError::CanonicalizationFailed`] si `key` est vide.
pub fn hmac_sha256_hex_with_domain(
    key: &[u8],
    domain: &[u8],
    message: &[u8],
) -> Result<String, GuardAdapterError> {
    let mut input = Vec::with_capacity(domain.len() + message.len());
    input.extend_from_slice(domain);
    input.extend_from_slice(message);
    hmac_sha256_hex(key, &input)
}

/// Vérifie en temps constant (`subtle::ConstantTimeEq`) un tag HMAC-SHA256 hexadécimal minuscule.
///
/// # Errors
/// Retourne [`GuardAdapterError::Unauthorized`] si le format ou le tag ne correspond pas.
pub fn verify_hmac_sha256_hex(
    key: &[u8],
    message: &[u8],
    expected_hex: &str,
) -> Result<(), GuardAdapterError> {
    if expected_hex.len() != 64
        || !expected_hex
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(GuardAdapterError::Unauthorized {
            reason: String::from("format de signature HMAC-SHA256 invalide"),
        });
    }

    let mut expected = [0_u8; 32];
    hex::decode_to_slice(expected_hex, &mut expected).map_err(|_| {
        GuardAdapterError::Unauthorized {
            reason: String::from("décodage hexadécimal de signature HMAC impossible"),
        }
    })?;

    let actual = hmac_sha256_bytes(key, message).map_err(|_| GuardAdapterError::Unauthorized {
        reason: String::from("clé HMAC invalide pour la vérification"),
    })?;

    if bool::from(actual.ct_eq(&expected)) {
        Ok(())
    } else {
        Err(GuardAdapterError::Unauthorized {
            reason: String::from("vérification HMAC-SHA256 échouée"),
        })
    }
}

/// Vérifie en temps constant un tag HMAC-SHA256 hexadécimal sur `domain || message`.
///
/// # Errors
/// Retourne [`GuardAdapterError::Unauthorized`] si le format ou le tag ne correspond pas.
pub fn verify_hmac_sha256_hex_with_domain(
    key: &[u8],
    domain: &[u8],
    message: &[u8],
    expected_hex: &str,
) -> Result<(), GuardAdapterError> {
    let mut input = Vec::with_capacity(domain.len() + message.len());
    input.extend_from_slice(domain);
    input.extend_from_slice(message);
    verify_hmac_sha256_hex(key, &input, expected_hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4231_hmac_sha256_vectors_match() {
        // Test Case 1
        let k1 = [0x0b_u8; 20];
        let tag1 = hmac_sha256_hex(&k1, b"Hi There");
        assert_eq!(
            tag1.as_deref(),
            Ok("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
        );

        // Test Case 2
        let tag2 = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            tag2.as_deref(),
            Ok("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843")
        );

        // Test Case 6 (clé > 64 octets hachée en préalable : 131 octets 0xaa)
        let k6 = [0xaa_u8; 131];
        let tag6 = hmac_sha256_hex(
            &k6,
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        assert_eq!(
            tag6.as_deref(),
            Ok("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54")
        );

        assert!(
            verify_hmac_sha256_hex(
                b"Jefe",
                b"what do ya want for nothing?",
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
            )
            .is_ok()
        );
        assert!(
            verify_hmac_sha256_hex(
                b"Jefe",
                b"what do ya want for nothing?",
                "5BDCC146BF60754E6A042426089575C75A003F089D2739839DEC58B964EC3843"
            )
            .is_err()
        );
    }

    #[test]
    fn sanitize_attributes_catches_camelcase_nested_json_and_key_redaction() {
        let mut ok_attrs = BTreeMap::new();
        ok_attrs.insert(String::from("verb"), String::from("task-runner"));
        ok_attrs.insert(
            String::from("path"),
            String::from("/workspace/flask-app/main.py"),
        );
        ok_attrs.insert(
            String::from("metadata_json"),
            String::from(r#"{"scope":"project","step":1}"#),
        );
        assert!(sanitize_attributes(&ok_attrs).is_ok());

        for k in [
            "secret",
            "api_key",
            "x-api-key",
            "bearer_token",
            "password",
            "hmac_key",
            "accessToken",
            "clientSecret",
            "userPassword",
            "jwtToken",
            "oauthSecret",
            "bearerAuth",
            "bearer_CANARY_LEAK",
        ] {
            let mut m = BTreeMap::new();
            m.insert(String::from(k), String::from("harmless"));
            let err = sanitize_attributes(&m).err();
            assert!(err.is_some(), "clé {k} devait être refusée");
            if let Some(e) = err {
                assert!(
                    !e.to_string().contains("CANARY_LEAK"),
                    "clé brute ne doit jamais fuir dans l'erreur: {e}"
                );
            }
        }

        for v in [
            "Bearer abc",
            "Bearer\tabc",
            "Basic\tYWRtaW46cGFzcw==",
            "sk-proj-12345",
            "prefix:sk-ant-123",
            "AKIA1234567890",
            "-----BEGIN RSA PRIVATE KEY-----",
            "https://user:pass@example.com/a",
            "secret_key=abc",
            "private_key=abc",
            "api-key=abc",
            "Authorization: xyz",
            "X-Api-Key: xyz",
            "password: xyz",
            "épassword=hunter2",
            r#"payload={"api_key":"hunter2"}"#,
            "log: {'client_secret':'xyz'}",
            r#"{"nested":[{"client_secret":"val"}]}"#,
            r#"{"nested":[{"note":"Bearer\teyJ123"}]}"#,
        ] {
            let mut m = BTreeMap::new();
            m.insert(String::from("note"), String::from(v));
            assert!(
                sanitize_attributes(&m).is_err(),
                "valeur '{v}' devait être refusée"
            );
        }
    }

    #[test]
    fn canonical_jcs_and_hmac_vectors_match_ai_guard_spec() {
        let key = b"unleash-guard-v1-test-hmac-key-0123456789abcdef";

        // 1. health_v1_healthy
        let health_json = r#"{"schema_version":"unleash.guard.v1","status":"healthy","contract_version":"unleash.guard.v1","policy_version":"12","checked_at_ms":1764860400123,"signature_sha256":"fb263c41b4ce2ff2de26196c778297c2026bc3c815817697a07bbf759a1ee340"}"#;
        let health = GuardHealthResponse::parse_strict(health_json).unwrap();
        assert_eq!(
            hex::encode(health.canonical_signing_bytes().unwrap()),
            "7b22636865636b65645f61745f6d73223a313736343836303430303132332c22636f6e74726163745f76657273696f6e223a22756e6c656173682e67756172642e7631222c22706f6c6963795f76657273696f6e223a223132222c22736368656d615f76657273696f6e223a22756e6c656173682e67756172642e7631222c22737461747573223a226865616c746879227d"
        );
        assert!(health.verify_hmac(key).is_ok());

        // 2. evaluate_v1_allow_with_expiry
        let eval_allow_json = r#"{"schema_version":"unleash.guard.v1","request_id":"0193a8c0-0001-7000-8000-000000000001","decision":"allow","evaluation_id":"0193a8c0-0006-7000-8000-000000000006","policy_version":"12","reason_code":"POLICY_ALLOW","reason_message":"Local workspace write allowed under strict confinement.","expires_at_ms":1764860460000,"constraints":[],"signature_sha256":"022eb8f7ec0f8f3029c1487c82b1bbcb56937ced8521f13c4eab3933218d8357"}"#;
        let eval_allow = GuardEvaluateResponse::parse_strict(eval_allow_json).unwrap();
        assert_eq!(
            hex::encode(eval_allow.canonical_signing_bytes().unwrap()),
            "7b22636f6e73747261696e7473223a5b5d2c226465636973696f6e223a22616c6c6f77222c226576616c756174696f6e5f6964223a2230313933613863302d303030362d373030302d383030302d303030303030303030303036222c22657870697265735f61745f6d73223a313736343836303436303030302c22706f6c6963795f76657273696f6e223a223132222c22726561736f6e5f636f6465223a22504f4c4943595f414c4c4f57222c22726561736f6e5f6d657373616765223a224c6f63616c20776f726b737061636520777269746520616c6c6f77656420756e6465722073747269637420636f6e66696e656d656e742e222c22726571756573745f6964223a2230313933613863302d303030312d373030302d383030302d303030303030303030303031222c22736368656d615f76657273696f6e223a22756e6c656173682e67756172642e7631227d"
        );
        assert!(eval_allow.verify_hmac(key).is_ok());

        // 3. evaluate_v1_deny_omits_expires_at_ms
        let eval_deny_json = r#"{"schema_version":"unleash.guard.v1","request_id":"0193a8c0-0001-7000-8000-000000000002","decision":"deny","evaluation_id":"0193a8c0-0006-7000-8000-000000000007","policy_version":"12","reason_code":"SUBJECT_REVOKED","reason_message":"Subject revoked durably.","constraints":[],"signature_sha256":"d6f8b87b37f0d55553266b315767c2b8261a932c9123a31135f9d23d3f3628a8"}"#;
        let eval_deny = GuardEvaluateResponse::parse_strict(eval_deny_json).unwrap();
        assert_eq!(
            hex::encode(eval_deny.canonical_signing_bytes().unwrap()),
            "7b22636f6e73747261696e7473223a5b5d2c226465636973696f6e223a2264656e79222c226576616c756174696f6e5f6964223a2230313933613863302d303030362d373030302d383030302d303030303030303030303037222c22706f6c6963795f76657273696f6e223a223132222c22726561736f6e5f636f6465223a225355424a4543545f5245564f4b4544222c22726561736f6e5f6d657373616765223a225375626a656374207265766f6b65642064757261626c792e222c22726571756573745f6964223a2230313933613863302d303030312d373030302d383030302d303030303030303030303032222c22736368656d615f76657273696f6e223a22756e6c656173682e67756172642e7631227d"
        );
        assert!(eval_deny.verify_hmac(key).is_ok());

        // 4. capabilities_v1
        let caps_json = r#"{"schema_version":"unleash.guard.v1","protocol_version":"unleash.guard_port.v1","contract_versions":["unleash.guard.v1","unleash.guard.v1.1"],"mapping_profiles":["unleash.guard_mapping.none_accepted.v1","unleash.guard_mapping.approval_v1"],"default_mapping_profile":"unleash.guard_mapping.none_accepted.v1","supports_revocation":true,"supports_suspend_resume":false,"supports_execute_authorized_action":false,"supports_remote_approval":true,"supports_remote_policy_write":false,"supports_policy_summary":true,"supports_audit_reference":true,"supported_obligations":[],"supported_effect_classes":["local_write","process_exec","terminal_input","git_local_write","git_remote","connector_read","connector_write","browser_action","model_dispatch","network_egress"],"max_timeout_ms":60000,"recommended_timeout_ms":5000,"checked_at_ms":1764860400123,"signature_sha256":"464abc3f90873bebc6905095be409bc4ca982264bd1a9c5269792d5e260c4444"}"#;
        let caps = WireCapabilitiesResponse::parse_strict(caps_json).unwrap();
        assert_eq!(
            hex::encode(caps.canonical_signing_bytes().unwrap()),
            "7b22636865636b65645f61745f6d73223a313736343836303430303132332c22636f6e74726163745f76657273696f6e73223a5b22756e6c656173682e67756172642e7631222c22756e6c656173682e67756172642e76312e31225d2c2264656661756c745f6d617070696e675f70726f66696c65223a22756e6c656173682e67756172645f6d617070696e672e6e6f6e655f61636365707465642e7631222c226d617070696e675f70726f66696c6573223a5b22756e6c656173682e67756172645f6d617070696e672e6e6f6e655f61636365707465642e7631222c22756e6c656173682e67756172645f6d617070696e672e617070726f76616c5f7631225d2c226d61785f74696d656f75745f6d73223a36303030302c2270726f746f636f6c5f76657273696f6e223a22756e6c656173682e67756172645f706f72742e7631222c227265636f6d6d656e6465645f74696d656f75745f6d73223a353030302c22736368656d615f76657273696f6e223a22756e6c656173682e67756172642e7631222c22737570706f727465645f6566666563745f636c6173736573223a5b226c6f63616c5f7772697465222c2270726f636573735f65786563222c227465726d696e616c5f696e707574222c226769745f6c6f63616c5f7772697465222c226769745f72656d6f7465222c22636f6e6e6563746f725f72656164222c22636f6e6e6563746f725f7772697465222c2262726f777365725f616374696f6e222c226d6f64656c5f6469737061746368222c226e6574776f726b5f656772657373225d2c22737570706f727465645f6f626c69676174696f6e73223a5b5d2c22737570706f7274735f61756469745f7265666572656e6365223a747275652c22737570706f7274735f657865637574655f617574686f72697a65645f616374696f6e223a66616c73652c22737570706f7274735f706f6c6963795f73756d6d617279223a747275652c22737570706f7274735f72656d6f74655f617070726f76616c223a747275652c22737570706f7274735f72656d6f74655f706f6c6963795f7772697465223a66616c73652c22737570706f7274735f7265766f636174696f6e223a747275652c22737570706f7274735f73757370656e645f726573756d65223a66616c73657d"
        );
        assert!(caps.verify_hmac(key).is_ok());

        // 5. revocation_v1 (project_id = null conservé dans le JCS)
        let rev_json = r#"{"schema_version":"unleash.guard.v1","request_id":"0193a8c0-1000-7000-8000-000000000001","revocation_id":"0193a8c0-1000-7000-8000-000000000002","remote_ref":"aig-rev-0193a8c0-1000-7000-8000-000000000002","status":"revoked","subject_kind":"agent","subject_key":"agent:0193a8c0-0004-7000-8000-000000000004","scope":"global","project_id":null,"reason":"Anomalous shell tool behavior detected.","revision":42,"revoked_at_ms":1764860415000,"audit_ref":"audit:tenant-a:seq:108","signature_sha256":"7bea453550ad8526b490ebf22464b86a92031b35317e26327af1d76f89b1e538"}"#;
        let rev = WireRevocationResponse::parse_strict(rev_json).unwrap();
        assert_eq!(
            hex::encode(rev.canonical_signing_bytes().unwrap()),
            "7b2261756469745f726566223a2261756469743a74656e616e742d613a7365713a313038222c2270726f6a6563745f6964223a6e756c6c2c22726561736f6e223a22416e6f6d616c6f7573207368656c6c20746f6f6c206265686176696f722064657465637465642e222c2272656d6f74655f726566223a226169672d7265762d30313933613863302d313030302d373030302d383030302d303030303030303030303032222c22726571756573745f6964223a2230313933613863302d313030302d373030302d383030302d303030303030303030303031222c227265766973696f6e223a34322c227265766f636174696f6e5f6964223a2230313933613863302d313030302d373030302d383030302d303030303030303030303032222c227265766f6b65645f61745f6d73223a313736343836303431353030302c22736368656d615f76657273696f6e223a22756e6c656173682e67756172642e7631222c2273636f7065223a22676c6f62616c222c22737461747573223a227265766f6b6564222c227375626a6563745f6b6579223a226167656e743a30313933613863302d303030342d373030302d383030302d303030303030303030303034222c227375626a6563745f6b696e64223a226167656e74227d"
        );
        assert!(rev.verify_hmac(key).is_ok());

        // 6. policy_summary_v1 (external_admin_url = null conservé dans le JCS)
        let pol_json = r#"{"schema_version":"unleash.guard.v1","policy_version":"12","policy_revision":12,"policy_digest":"sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","profile":"strict","remote_write_supported":false,"external_admin_url":null,"summary":"Strict policy active.","jev_enabled":false,"active_revocations_count":1,"checked_at_ms":1764860420000,"signature_sha256":"e3a27cd832040fd9c1edffe3fe4d541ba86529e0b65ebe2b5831960709429994"}"#;
        let pol = WirePolicySummaryResponse::parse_strict(pol_json).unwrap();
        assert_eq!(
            hex::encode(pol.canonical_signing_bytes().unwrap()),
            "7b226163746976655f7265766f636174696f6e735f636f756e74223a312c22636865636b65645f61745f6d73223a313736343836303432303030302c2265787465726e616c5f61646d696e5f75726c223a6e756c6c2c226a65765f656e61626c6564223a66616c73652c22706f6c6963795f646967657374223a227368613235363a63636363636363636363636363636363636363636363636363636363636363636363636363636363636363636363636363636363636363636363636363636363222c22706f6c6963795f7265766973696f6e223a31322c22706f6c6963795f76657273696f6e223a223132222c2270726f66696c65223a22737472696374222c2272656d6f74655f77726974655f737570706f72746564223a66616c73652c22736368656d615f76657273696f6e223a22756e6c656173682e67756172642e7631222c2273756d6d617279223a2253747269637420706f6c696379206163746976652e227d"
        );
        assert!(pol.verify_hmac(key).is_ok());

        // 7. audit_reference_v1 (revocation_id = null conservé, expires_at_ms présent)
        let audit_json = r#"{"schema_version":"unleash.guard.v1","audit_id":"audit:tenant-a:seq:108","kind":"evaluate","status":"committed","observed_at_ms":1764860415123,"audit_seq":108,"audit_hash":"sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","request_id":"0193a8c0-0001-7000-8000-000000000001","evaluation_id":"0193a8c0-0006-7000-8000-000000000006","revocation_id":null,"request_hash":"sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee","decision":"allow","reason_code":"POLICY_ALLOW","policy_version":"12","expires_at_ms":1764860460000,"signature_sha256":"ca7ae5f97b5323e80fb0dc01f055d13f77e523369587d619306e4c4dca37331a"}"#;
        let audit = WireAuditReferenceResponse::parse_strict(audit_json).unwrap();
        assert_eq!(
            hex::encode(audit.canonical_signing_bytes().unwrap()),
            "7b2261756469745f68617368223a227368613235363a64646464646464646464646464646464646464646464646464646464646464646464646464646464646464646464646464646464646464646464646464646464222c2261756469745f6964223a2261756469743a74656e616e742d613a7365713a313038222c2261756469745f736571223a3130382c226465636973696f6e223a22616c6c6f77222c226576616c756174696f6e5f6964223a2230313933613863302d303030362d373030302d383030302d303030303030303030303036222c22657870697265735f61745f6d73223a313736343836303436303030302c226b696e64223a226576616c75617465222c226f627365727665645f61745f6d73223a313736343836303431353132332c22706f6c6963795f76657273696f6e223a223132222c22726561736f6e5f636f6465223a22504f4c4943595f414c4c4f57222c22726571756573745f68617368223a227368613235363a65656565656565656565656565656565656565656565656565656565656565656565656565656565656565656565656565656565656565656565656565656565222c22726571756573745f6964223a2230313933613863302d303030312d373030302d383030302d303030303030303030303031222c227265766f636174696f6e5f6964223a6e756c6c2c22736368656d615f76657273696f6e223a22756e6c656173682e67756172642e7631222c22737461747573223a22636f6d6d6974746564227d"
        );
        assert!(audit.verify_hmac(key).is_ok());

        // 8. evaluate_v1_1_allow (parité JCS/HMAC du profil étendu v1.1)
        let v1_1_val: serde_json::Value = serde_json::from_str(
            r#"{"schema_version":"unleash.guard.v1.1","request_id":"0193a8c0-0001-7000-8000-000000000003","authorization_evaluation_id":"0193a8c0-0006-7000-8000-000000000009","decision":"allow","evaluation_id":"0193a8c0-0006-7000-8000-000000000009","policy_version":"12","policy_revision":12,"reason_code":"POLICY_ALLOW","reason_message":"Allowed under v1.1.","reasons":[{"code":"POLICY_ALLOW","message":"Allowed under v1.1.","source":"policy"}],"expires_at_ms":1764860460000,"constraints":[],"audit_ref":"audit:tenant-a:seq:109","request_hash":"sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"}"#,
        ).unwrap();
        let v1_1_jcs = serde_jcs::to_vec(&v1_1_val).unwrap();
        assert_eq!(
            hex::encode(&v1_1_jcs),
            "7b2261756469745f726566223a2261756469743a74656e616e742d613a7365713a313039222c22617574686f72697a6174696f6e5f6576616c756174696f6e5f6964223a2230313933613863302d303030362d373030302d383030302d303030303030303030303039222c22636f6e73747261696e7473223a5b5d2c226465636973696f6e223a22616c6c6f77222c226576616c756174696f6e5f6964223a2230313933613863302d303030362d373030302d383030302d303030303030303030303039222c22657870697265735f61745f6d73223a313736343836303436303030302c22706f6c6963795f7265766973696f6e223a31322c22706f6c6963795f76657273696f6e223a223132222c22726561736f6e5f636f6465223a22504f4c4943595f414c4c4f57222c22726561736f6e5f6d657373616765223a22416c6c6f77656420756e6465722076312e312e222c22726561736f6e73223a5b7b22636f6465223a22504f4c4943595f414c4c4f57222c226d657373616765223a22416c6c6f77656420756e6465722076312e312e222c22736f75726365223a22706f6c696379227d5d2c22726571756573745f68617368223a227368613235363a66666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666222c22726571756573745f6964223a2230313933613863302d303030312d373030302d383030302d303030303030303030303033222c22736368656d615f76657273696f6e223a22756e6c656173682e67756172642e76312e31227d"
        );
        assert!(
            verify_hmac_sha256_hex_with_domain(
                key,
                b"unleash.guard.evaluate_response.v1_1\0",
                &v1_1_jcs,
                "8ad0469da76b76948559fb97615bea0f5fff7ab288cab0e8878c78743470bbf7"
            )
            .is_ok()
        );
    }

    #[test]
    fn canonical_null_fields_are_preserved_in_jcs_for_signed_lot2_responses() {
        let key = b"test-nullability-hmac-key-0123456789abcdef";

        let mut rev = WireRevocationResponse {
            schema_version: String::from("unleash.guard.v1"),
            request_id: String::from("req-1"),
            revocation_id: String::from("rev-1"),
            remote_ref: String::from("aig-rev-1"),
            status: String::from("revoked"),
            subject_kind: String::from("principal"),
            subject_key: String::from("principal:alice"),
            scope: String::from("global"),
            project_id: None,
            reason: String::from("revoked"),
            revision: 1,
            revoked_at_ms: 1_764_860_415_000,
            audit_ref: String::from("audit:default:seq:1"),
            audit: None,
            signature_sha256: None,
        };
        let rev_jcs = String::from_utf8(rev.canonical_signing_bytes().unwrap()).unwrap();
        assert!(rev_jcs.contains(r#""project_id":null"#));
        rev.sign_hmac(key).unwrap();
        assert!(rev.verify_hmac(key).is_ok());

        let mut pol = WirePolicySummaryResponse {
            schema_version: String::from("unleash.guard.v1"),
            policy_version: String::from("3"),
            policy_revision: 3,
            policy_digest: format!("sha256:{}", "a".repeat(64)),
            profile: String::from("strict"),
            remote_write_supported: false,
            external_admin_url: None,
            summary: String::from("ok"),
            jev_enabled: false,
            active_revocations_count: 0,
            checked_at_ms: 1_764_860_420_000,
            signature_sha256: None,
        };
        let pol_jcs = String::from_utf8(pol.canonical_signing_bytes().unwrap()).unwrap();
        assert!(pol_jcs.contains(r#""external_admin_url":null"#));
        pol.sign_hmac(key).unwrap();
        assert!(pol.verify_hmac(key).is_ok());

        let mut audit_rev = WireAuditReferenceResponse {
            schema_version: String::from("unleash.guard.v1"),
            audit_id: String::from("audit:default:seq:2"),
            kind: String::from("revocation"),
            status: String::from("committed"),
            observed_at_ms: 1_764_860_421_000,
            audit_seq: 2,
            audit_hash: format!("sha256:{}", "b".repeat(64)),
            request_id: String::from("req-1"),
            evaluation_id: None,
            revocation_id: Some(String::from("rev-1")),
            request_hash: format!("sha256:{}", "c".repeat(64)),
            decision: None,
            reason_code: None,
            policy_version: None,
            expires_at_ms: None,
            signature_sha256: None,
        };
        let audit_jcs = String::from_utf8(audit_rev.canonical_signing_bytes().unwrap()).unwrap();
        for null_field in [
            r#""evaluation_id":null"#,
            r#""decision":null"#,
            r#""reason_code":null"#,
            r#""policy_version":null"#,
            r#""expires_at_ms":null"#,
        ] {
            assert!(
                audit_jcs.contains(null_field),
                "{null_field} manquant dans JCS: {audit_jcs}"
            );
        }
        audit_rev.sign_hmac(key).unwrap();
        assert!(audit_rev.verify_hmac(key).is_ok());
    }

    #[test]
    fn wire_revocation_request_maps_all_seven_categories() {
        use unleash_action_broker::TypedSubjectRef;
        use unleash_domain::{ActorId, AgentId, InvocationId, ProjectId, ReplayWorkerId, Revision};

        let samples = [
            (
                TypedSubjectRef::Agent(AgentId::from_u128(1)),
                "agent",
                None,
                "global",
            ),
            (
                TypedSubjectRef::Invocation(InvocationId::from_u128(2)),
                "invocation",
                None,
                "global",
            ),
            (
                TypedSubjectRef::ReplayWorker(ReplayWorkerId::from_u128(3)),
                "replay_worker",
                Some(ProjectId::from_u128(99)),
                "project",
            ),
            (
                TypedSubjectRef::Principal(ActorId::new("alice").unwrap()),
                "principal",
                None,
                "global",
            ),
            (
                TypedSubjectRef::RoleVersion(unleash_action_broker::RoleVersionRef {
                    role_id: String::from("reviewer"),
                    version: 4,
                }),
                "role_version",
                None,
                "global",
            ),
            (
                TypedSubjectRef::SkillVersion(unleash_action_broker::SkillVersionRef {
                    skill_id: String::from("rust-test"),
                    version: 7,
                }),
                "skill_version",
                Some(ProjectId::from_u128(100)),
                "project",
            ),
            (
                TypedSubjectRef::ControlPlane(String::from("scheduler")),
                "control_plane",
                None,
                "global",
            ),
        ];

        for (subj, expected_kind, project_id, expected_scope) in samples {
            let broker_req = GuardSubjectActionRequest {
                subject_key: subj.canonical_key(),
                project_id,
                reason: String::from("policy action"),
                revision: Revision::new(1),
                actor_id: Some(String::from("admin-1")),
                revocation_id: None,
            };
            let wire = WireRevocationRequest::from_broker_request(
                &broker_req,
                "unleash.guard.v1",
                String::from("req-1"),
                String::from("rev-1"),
                "fallback-actor",
            )
            .unwrap();
            assert_eq!(wire.subject_kind, expected_kind);
            assert_eq!(wire.scope, expected_scope);
            assert_eq!(wire.project_id, project_id.map(|p| p.to_string()));
            let serialized = serde_json::to_string(&wire).unwrap();
            if project_id.is_none() {
                assert!(serialized.contains(r#""project_id":null"#));
            }
        }
    }

    #[test]
    fn wire_revocation_request_rejects_invalid_keys_and_revisions() {
        use unleash_domain::Revision;

        for bad_key in [
            "unknown:1",
            "role:bad@0",
            "role:bad@01",
            "skill:no_version",
            "agent:   ",
        ] {
            let bad = GuardSubjectActionRequest {
                subject_key: String::from(bad_key),
                project_id: None,
                reason: String::from("bad"),
                revision: Revision::new(1),
                actor_id: Some(String::from("admin-1")),
                revocation_id: None,
            };
            assert!(matches!(
                WireRevocationRequest::from_broker_request(
                    &bad,
                    "unleash.guard.v1",
                    String::from("r"),
                    String::from("v"),
                    "admin",
                ),
                Err(GuardAdapterError::InvalidRequest { .. })
            ));
        }

        let zero_rev = GuardSubjectActionRequest {
            subject_key: String::from("agent:abc"),
            project_id: None,
            reason: String::from("bad rev"),
            revision: Revision::INITIAL,
            actor_id: Some(String::from("admin-1")),
            revocation_id: None,
        };
        assert!(matches!(
            WireRevocationRequest::from_broker_request(
                &zero_rev,
                "unleash.guard.v1",
                String::from("r"),
                String::from("v"),
                "admin",
            ),
            Err(GuardAdapterError::InvalidRequest { .. })
        ));
    }

    #[test]
    fn guard_evaluate_response_v1_1_matches_jcs_hmac_vector_and_request_rejects_dup_subject_attr() {
        let key = b"unleash-guard-v1-test-hmac-key-0123456789abcdef";
        let mut resp = GuardEvaluateResponseV1_1::parse_strict(
            r#"{"schema_version":"unleash.guard.v1.1","request_id":"0193a8c0-0001-7000-8000-000000000003","authorization_evaluation_id":"0193a8c0-0006-7000-8000-000000000009","decision":"allow","evaluation_id":"0193a8c0-0006-7000-8000-000000000009","policy_version":"12","policy_revision":12,"reason_code":"POLICY_ALLOW","reason_message":"Allowed under v1.1.","reasons":[{"code":"POLICY_ALLOW","message":"Allowed under v1.1.","source":"policy"}],"expires_at_ms":1764860460000,"constraints":[],"audit_ref":"audit:tenant-a:seq:109","request_hash":"sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff","signature_sha256":"8ad0469da76b76948559fb97615bea0f5fff7ab288cab0e8878c78743470bbf7"}"#,
        )
        .unwrap();
        assert!(resp.verify_hmac(key).is_ok());
        let expected_sig = resp.signature_sha256.clone();
        resp.sign_hmac(key).unwrap();
        assert_eq!(resp.signature_sha256, expected_sig);

        let mut req = GuardEvaluateRequestV1_1 {
            schema_version: String::from("unleash.guard.v1.1"),
            request_id: String::from("req-v11"),
            authorization_evaluation_id: String::from("eval-1"),
            action_id: ActionId::from_u128(1),
            action_kind: String::from("local_write"),
            verb: String::from("fs.write"),
            subject: SubjectV1_1 {
                kind: String::from("control_plane"),
                canonical_key: String::from("principal:alice"),
                principal_id: String::from("alice"),
                cause_ref: String::from("cmd:1"),
                invocation_id: None,
                attempt_id: None,
                replay_worker_id: None,
                agent_id: None,
                mission_id: None,
                role_id: None,
                role_version: None,
            },
            target_scope: String::from("global|scope_rev:1|policy_rev:1"),
            resources: vec![String::from("/workspace/a.txt")],
            resource_count: 1,
            policy_digest: format!("sha256:{}", "a".repeat(64)),
            intent_digest: format!("sha256:{}", "b".repeat(64)),
            action_deadline_ms: 1_767_225_900_000,
            isolation_requirements: IsolationRequirementsV1_1 {
                mode: String::from("standard"),
                require_process_confinement: false,
                required_capabilities: Vec::new(),
            },
            approval_resolution: None,
            attributes: BTreeMap::new(),
        };
        assert!(req.validate().is_ok());
        req.attributes
            .insert(String::from("principal_id"), String::from("alice"));
        assert!(matches!(
            req.validate(),
            Err(GuardAdapterError::InvalidRequest { .. })
        ));
    }
}
