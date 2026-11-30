// SPDX-License-Identifier: Apache-2.0
//! Modèle fermé et canonicalisation RFC 8785 des manifestes de release (`Q-16`).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::UpdateError;

/// Version courante du schéma de manifeste de release.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Canal de distribution autorisé pour une mise à jour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseChannel {
    /// Canal stable (aucune pré-release admise).
    Stable,
    /// Canal bêta.
    Beta,
}

impl fmt::Display for ReleaseChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stable => f.write_str("stable"),
            Self::Beta => f.write_str("beta"),
        }
    }
}

/// Manifeste strict d'un artefact de release signé.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    /// Version de schéma du manifeste (actuellement `1`).
    pub schema_version: u32,
    /// Version sémantique de la release candidate.
    pub version: semver::Version,
    /// Canal de publication (`stable` ou `beta`).
    pub channel: ReleaseChannel,
    /// Cible plateforme (ex. `aarch64-apple-darwin`).
    pub platform: String,
    /// URL HTTPS de l'artefact à télécharger.
    pub asset_url: String,
    /// Empreinte SHA-256 hexadécimale en minuscules (64 caractères).
    pub sha256: String,
    /// Taille exacte attendue de l'artefact en octets.
    pub size_bytes: u64,
    /// Version minimale compatible requise pour appliquer cette mise à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_compatible_version: Option<semver::Version>,
}

impl ReleaseManifest {
    /// Désérialise un manifeste JSON en rejetant tout champ inconnu.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidManifest`] si le JSON est invalide ou incomplet.
    pub fn parse_strict_json(_raw: &str) -> Result<Self, UpdateError> {
        Err(UpdateError::NotImplemented("ReleaseManifest::parse_strict_json"))
    }

    /// Valide les invariants structurels du manifeste.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidManifest`] si un champ viole le contrat.
    pub fn validate(&self) -> Result<(), UpdateError> {
        Err(UpdateError::NotImplemented("ReleaseManifest::validate"))
    }

    /// Sérialise le manifeste au format JSON canonique RFC 8785 après validation.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidManifest`] ou [`UpdateError::CanonicalizationFailed`].
    pub fn canonical_json_bytes(&self) -> Result<Vec<u8>, UpdateError> {
        Err(UpdateError::NotImplemented("ReleaseManifest::canonical_json_bytes"))
    }

    /// Décode le champ `sha256` en 32 octets bruts.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidManifest`] si l'empreinte n'est pas un hexadécimal valide.
    pub fn expected_sha256_bytes(&self) -> Result<[u8; 32], UpdateError> {
        Err(UpdateError::NotImplemented("ReleaseManifest::expected_sha256_bytes"))
    }
}

/// Signature Ed25519 détachée couvrant la représentation canonique RFC 8785 du manifeste.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetachedSignature {
    /// Identifiant de clé permettant la rotation multi-clés.
    pub key_id: String,
    /// Signature Ed25519 encodée en base64 standard (64 octets décodés).
    pub signature_base64: String,
}

/// Enveloppe associant un manifeste de release et sa signature détachée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedReleaseManifest {
    /// Charge du manifeste de release.
    pub manifest: ReleaseManifest,
    /// Signature Ed25519 détachée.
    pub signature: DetachedSignature,
}

impl SignedReleaseManifest {
    /// Désérialise une enveloppe signée JSON en rejetant tout champ inconnu.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidManifest`] si le JSON est invalide ou contient des champs inconnus.
    pub fn parse_strict_json(_raw: &str) -> Result<Self, UpdateError> {
        Err(UpdateError::NotImplemented("SignedReleaseManifest::parse_strict_json"))
    }
}

/// Clé publique Ed25519 de confiance, identifiée pour la rotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedPublicKey {
    key_id: String,
    ed25519_bytes: [u8; 32],
}

impl TrustedPublicKey {
    /// Construit une clé publique de confiance à partir de ses 32 octets bruts.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidPublicKey`] si `key_id` est vide.
    pub fn from_bytes(
        key_id: impl Into<String>,
        ed25519_bytes: [u8; 32],
    ) -> Result<Self, UpdateError> {
        let key_id = key_id.into();
        if key_id.trim().is_empty() {
            return Err(UpdateError::InvalidPublicKey(String::from("key_id vide")));
        }
        Ok(Self {
            key_id,
            ed25519_bytes,
        })
    }

    /// Construit une clé publique de confiance à partir d'une chaîne base64 standard de 32 octets.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidPublicKey`] si l'identifiant, le base64 ou la longueur est invalide.
    pub fn from_base64(
        _key_id: impl Into<String>,
        _encoded: &str,
    ) -> Result<Self, UpdateError> {
        Err(UpdateError::NotImplemented("TrustedPublicKey::from_base64"))
    }

    /// Retourne l'identifiant de la clé.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// Retourne les 32 octets bruts de la clé publique Ed25519.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.ed25519_bytes
    }
}
