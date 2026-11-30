// SPDX-License-Identifier: Apache-2.0
//! Vérification cryptographique Ed25519, empreinte SHA-256 et politique de version/canal (`Q-16`).

use std::path::Path;

use crate::error::UpdateError;
use crate::manifest::{
    DetachedSignature, ReleaseChannel, ReleaseManifest, SignedReleaseManifest, TrustedPublicKey,
};

/// Politique locale appliquée avant tout téléchargement ou installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatePolicy {
    /// Version actuellement installée.
    pub current_version: semver::Version,
    /// Plateforme cible attendue (ex. `aarch64-apple-darwin`).
    pub target_platform: String,
    /// Canal autorisé par l'utilisateur.
    pub allowed_channel: ReleaseChannel,
    /// Autoriser explicitement la réinstallation d'une version identique (`false` par défaut).
    pub allow_reinstall: bool,
}

impl UpdatePolicy {
    /// Crée une politique stricte refusant rétrogradation et réinstallation silencieuse.
    pub fn new(
        current_version: semver::Version,
        target_platform: impl Into<String>,
        allowed_channel: ReleaseChannel,
    ) -> Self {
        Self {
            current_version,
            target_platform: target_platform.into(),
            allowed_channel,
            allow_reinstall: false,
        }
    }

    /// Active ou désactive l'autorisation explicite de réinstallation de la même version.
    pub const fn with_allow_reinstall(mut self, allow: bool) -> Self {
        self.allow_reinstall = allow;
        self
    }
}

/// Vérifie la signature détachée Ed25519 sur le JSON canonique RFC 8785 du manifeste.
///
/// # Errors
/// Retourne [`UpdateError`] si le manifeste est invalide, si la clé est inconnue ou si la signature échoue.
pub fn verify_manifest_signature(
    _manifest: &ReleaseManifest,
    _signature: &DetachedSignature,
    _trusted_keys: &[TrustedPublicKey],
) -> Result<(), UpdateError> {
    Err(UpdateError::NotImplemented("verify_manifest_signature"))
}

/// Vérifie un manifeste signé complet contre un trousseau de clés de confiance.
///
/// # Errors
/// Retourne [`UpdateError`] si la vérification cryptographique ou structurelle échoue.
pub fn verify_signed_manifest(
    signed: &SignedReleaseManifest,
    trusted_keys: &[TrustedPublicKey],
) -> Result<(), UpdateError> {
    verify_manifest_signature(&signed.manifest, &signed.signature, trusted_keys)
}

/// Applique la politique anti-downgrade, de canal, de compatibilité minimale et de plateforme.
///
/// # Errors
/// Retourne [`UpdateError`] si la mise à jour candidate enfreint la politique locale.
pub fn enforce_update_policy(
    _manifest: &ReleaseManifest,
    _policy: &UpdatePolicy,
) -> Result<(), UpdateError> {
    Err(UpdateError::NotImplemented("enforce_update_policy"))
}

/// Vérifie à la fois la signature Ed25519 et la politique de version/canal d'un manifeste signé.
///
/// # Errors
/// Retourne [`UpdateError`] si la signature ou la politique échoue.
pub fn verify_signed_manifest_for_policy(
    signed: &SignedReleaseManifest,
    trusted_keys: &[TrustedPublicKey],
    policy: &UpdatePolicy,
) -> Result<(), UpdateError> {
    verify_signed_manifest(signed, trusted_keys)?;
    enforce_update_policy(&signed.manifest, policy)
}

/// Calcule la taille et l'empreinte SHA-256 d'un fichier en lecture streamée (sans charger en RAM).
///
/// # Errors
/// Retourne [`UpdateError::Io`] en cas d'échec de lecture.
pub fn compute_file_sha256_streaming(_path: &Path) -> Result<(u64, String), UpdateError> {
    Err(UpdateError::NotImplemented("compute_file_sha256_streaming"))
}

/// Vérifie la taille exacte et l'empreinte SHA-256 d'un fichier déjà présent sur disque.
///
/// # Errors
/// Retourne [`UpdateError::SizeMismatch`], [`UpdateError::ChecksumMismatch`] ou [`UpdateError::Io`].
pub fn verify_file_digest_and_size(
    _path: &Path,
    _expected_size: u64,
    _expected_sha256_hex: &str,
) -> Result<(), UpdateError> {
    Err(UpdateError::NotImplemented("verify_file_digest_and_size"))
}
