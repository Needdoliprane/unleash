// SPDX-License-Identifier: Apache-2.0
//! Protocole HTTP/JSON canonique fermé de l'adaptateur AI-Guard (TDD red stub).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use unleash_domain::ActionId;

use crate::error::GuardAdapterError;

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
    /// Construit et valide une requête wire sans secret.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si un champ ou attribut contient une donnée sensible ou invalide.
    #[expect(
        clippy::too_many_arguments,
        reason = "Wire DTO explicit constructor covering all closed contract fields"
    )]
    pub fn new(
        _schema_version: impl Into<String>,
        _request_id: impl Into<String>,
        _action_id: ActionId,
        _action_kind: impl Into<String>,
        _target_scope: impl Into<String>,
        _policy_digest: impl Into<String>,
        _intent_digest: impl Into<String>,
        _attributes: BTreeMap<String, String>,
    ) -> Result<Self, GuardAdapterError> {
        Err(GuardAdapterError::InvalidRequest {
            reason: String::from("TDD red stub"),
        })
    }

    /// Valide tous les champs et attributs de la requête avant sérialisation.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si la requête est invalide ou porte un secret brut.
    pub fn validate(&self) -> Result<(), GuardAdapterError> {
        Err(GuardAdapterError::InvalidRequest {
            reason: String::from("TDD red stub"),
        })
    }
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
    /// Signature HMAC-SHA256 hexadécimale sur la forme canonique RFC 8785.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_sha256: Option<String>,
}

impl GuardEvaluateResponse {
    /// Sérialise le payload canonique RFC 8785 soumis à HMAC-SHA256 (hors `signature_sha256`).
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::CanonicalizationFailed`] si la canonisation échoue.
    pub fn canonical_signing_bytes(&self) -> Result<Vec<u8>, GuardAdapterError> {
        Err(GuardAdapterError::CanonicalizationFailed {
            detail: String::from("TDD red stub"),
        })
    }

    /// Signe la réponse en place avec la clé HMAC fournie.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError`] si la clé est vide ou la canonisation échoue.
    pub fn sign_hmac(&mut self, _key: &[u8]) -> Result<(), GuardAdapterError> {
        Err(GuardAdapterError::CanonicalizationFailed {
            detail: String::from("TDD red stub"),
        })
    }

    /// Vérifie la signature HMAC-SHA256 canonique en temps constant.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::Unauthorized`] si la signature manque ou diffère.
    pub fn verify_hmac(&self, _key: &[u8]) -> Result<(), GuardAdapterError> {
        Err(GuardAdapterError::Unauthorized {
            reason: String::from("TDD red stub"),
        })
    }

    /// Désérialise strictement une réponse JSON (clés dupliquées et champs inconnus refusés).
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::MalformedResponse`] si la réponse est invalide.
    pub fn parse_strict(_json_str: &str) -> Result<Self, GuardAdapterError> {
        Err(GuardAdapterError::MalformedResponse {
            detail: String::from("TDD red stub"),
        })
    }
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
}

impl GuardHealthResponse {
    /// Désérialise strictement une réponse santé JSON.
    ///
    /// # Errors
    /// Retourne [`GuardAdapterError::MalformedResponse`] si la réponse est invalide.
    pub fn parse_strict(_json_str: &str) -> Result<Self, GuardAdapterError> {
        Err(GuardAdapterError::MalformedResponse {
            detail: String::from("TDD red stub"),
        })
    }
}

/// Filtre défensif refusant toute clé ou valeur d'attribut portant un secret ou marqueur interdit.
///
/// # Errors
/// Retourne [`GuardAdapterError::SensitiveAttributeRejected`] avant toute sérialisation.
pub fn sanitize_attributes(
    _attributes: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, GuardAdapterError> {
    Err(GuardAdapterError::SensitiveAttributeRejected {
        field: String::from("stub"),
        reason: String::from("TDD red stub"),
    })
}

/// Calcule le tag HMAC-SHA256 en hexadécimal minuscule (64 caractères) selon RFC 2104.
///
/// # Errors
/// Retourne [`GuardAdapterError::CanonicalizationFailed`] si la clé est vide.
pub fn hmac_sha256_hex(_key: &[u8], _message: &[u8]) -> Result<String, GuardAdapterError> {
    Err(GuardAdapterError::CanonicalizationFailed {
        detail: String::from("TDD red stub"),
    })
}

/// Vérifie un tag HMAC-SHA256 hexadécimal en temps constant.
///
/// # Errors
/// Retourne [`GuardAdapterError::Unauthorized`] si la signature ne correspond pas.
pub fn verify_hmac_sha256_hex(
    _key: &[u8],
    _message: &[u8],
    _expected_hex: &str,
) -> Result<(), GuardAdapterError> {
    Err(GuardAdapterError::Unauthorized {
        reason: String::from("TDD red stub"),
    })
}
