// SPDX-License-Identifier: Apache-2.0
//! Protocole HTTP/JSON canonique fermé, filtre anti-fuites et HMAC-SHA256 RFC 8785 (`F017`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq as _;
use unleash_action_broker::{GuardConstraint, GuardEvaluateRequest as BrokerGuardEvaluateRequest};
use unleash_domain::ActionId;
use unleash_protocol::{canonical_sha256, from_json_str_strict};
use zeroize::Zeroizing;

use crate::error::GuardAdapterError;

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

/// Profondeur maximale d'inspection récursive d'une chaîne ressemblant à du JSON.
const MAX_JSON_INSPECT_DEPTH: usize = 32;

/// Séparateur de domaine HMAC-SHA256 pour [`GuardEvaluateResponse`].
pub const GUARD_EVALUATE_RESPONSE_HMAC_DOMAIN: &[u8] = b"unleash.guard.evaluate_response.v1\0";

/// Séparateur de domaine HMAC-SHA256 pour [`GuardHealthResponse`].
pub const GUARD_HEALTH_RESPONSE_HMAC_DOMAIN: &[u8] = b"unleash.guard.health_response.v1\0";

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
        let scope_prefix = req
            .project_id
            .map_or_else(|| String::from("global"), |pid| format!("project:{pid}"));
        let target_scope = format!(
            "{scope_prefix}|scope_rev:{}|policy_rev:{}",
            req.scope_revision.as_u64(),
            req.policy_revision.as_u64()
        );

        let policy_digest = canonical_sha256(&serde_json::json!({
            "policy_revision": req.policy_revision.as_u64(),
            "scope_revision": req.scope_revision.as_u64(),
            "mapping_profile_id": mapping_profile_id,
            "isolation_requirements": req.isolation_requirements,
        }))
        .map_err(|e| GuardAdapterError::CanonicalizationFailed {
            detail: e.to_string(),
        })?
        .as_prefixed_str();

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
        from_json_str_strict(json_str).map_err(|e| GuardAdapterError::MalformedResponse {
            detail: format!("réponse de santé JSON invalide : {e}"),
        })
    }
}

fn project_subject_attributes(
    subject: &unleash_action_broker::GuardSubjectSnapshot,
    attributes: &mut BTreeMap<String, String>,
) -> Result<(), GuardAdapterError> {
    attributes.insert(
        String::from("subject_kind"),
        String::from(match subject.kind {
            unleash_action_broker::SubjectKind::Invocation => "invocation",
            unleash_action_broker::SubjectKind::Replay => "replay",
            unleash_action_broker::SubjectKind::ControlPlane => "control_plane",
        }),
    );
    attributes.insert(
        String::from("principal_id"),
        subject.principal_id.as_str().to_owned(),
    );
    attributes.insert(String::from("cause_ref"), subject.cause_ref.clone());

    match subject.kind {
        unleash_action_broker::SubjectKind::Invocation => {
            if subject.replay_worker_id.is_some() {
                return Err(GuardAdapterError::InvalidRequest {
                    reason: String::from("un sujet Invocation ne peut pas porter replay_worker_id"),
                });
            }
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
        unleash_action_broker::SubjectKind::Replay => {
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
            if let Some(replay_worker_id) = subject.replay_worker_id {
                attributes.insert(
                    String::from("replay_worker_id"),
                    replay_worker_id.to_string(),
                );
            }
        }
        unleash_action_broker::SubjectKind::ControlPlane => {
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
    if let Some(mission_id) = subject.mission_id {
        attributes.insert(String::from("mission_id"), mission_id.to_string());
    }
    if let Some(role) = &subject.role_version {
        if role.role_id.trim().is_empty() || role.version == 0 {
            return Err(GuardAdapterError::InvalidRequest {
                reason: String::from("role_version exige un role_id non vide et une version > 0"),
            });
        }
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
}
