// SPDX-License-Identifier: Apache-2.0
//! Vérification cryptographique Ed25519, empreinte SHA-256 et politique de version/canal (`Q-16`).

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ring::signature::{ED25519, UnparsedPublicKey};
use sha2::{Digest as _, Sha256};

use crate::error::UpdateError;
use crate::manifest::{
    DetachedSignature, ReleaseChannel, ReleaseManifest, SignedReleaseManifest, TrustedPublicKey,
    parse_sha256_hex, validate_key_id,
};

const STREAM_BUFFER_BYTES: usize = 64 * 1024;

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
    #[must_use]
    pub const fn with_allow_reinstall(mut self, allow: bool) -> Self {
        self.allow_reinstall = allow;
        self
    }
}

fn validate_and_find_trusted_key<'a>(
    trusted_keys: &'a [TrustedPublicKey],
    key_id: &str,
) -> Result<&'a TrustedPublicKey, UpdateError> {
    let mut seen_ids = BTreeSet::new();
    let mut matched: Option<&'a TrustedPublicKey> = None;
    for candidate in trusted_keys {
        if !seen_ids.insert(candidate.key_id()) {
            return Err(UpdateError::InvalidPublicKey(format!(
                "trousseau invalide : key_id dupliqué '{}'",
                candidate.key_id()
            )));
        }
        if candidate.key_id() == key_id {
            matched = Some(candidate);
        }
    }
    matched.ok_or_else(|| UpdateError::UnknownKeyId {
        key_id: key_id.to_owned(),
    })
}

/// Vérifie la signature détachée Ed25519 sur la charge à séparation de domaine
/// (`RELEASE_MANIFEST_SIGNATURE_DOMAIN || canonical_json_bytes`).
///
/// # Errors
/// Retourne [`UpdateError`] si le manifeste ou le trousseau est invalide, si la clé est inconnue
/// ou si la signature échoue.
pub fn verify_manifest_signature(
    manifest: &ReleaseManifest,
    signature: &DetachedSignature,
    trusted_keys: &[TrustedPublicKey],
) -> Result<(), UpdateError> {
    manifest.validate()?;
    if !validate_key_id(&signature.key_id) {
        return Err(UpdateError::InvalidSignatureEncoding(String::from(
            "key_id vide ou entouré d'espaces",
        )));
    }
    let key = validate_and_find_trusted_key(trusted_keys, &signature.key_id)?;
    let sig_vec = BASE64_STANDARD
        .decode(signature.signature_base64.trim())
        .map_err(|e| UpdateError::InvalidSignatureEncoding(format!("base64 invalide : {e}")))?;
    let sig_bytes: [u8; 64] = sig_vec.try_into().map_err(|_| {
        UpdateError::InvalidSignatureEncoding(String::from(
            "une signature Ed25519 doit mesurer exactement 64 octets",
        ))
    })?;
    let payload = manifest.signed_payload_bytes()?;
    UnparsedPublicKey::new(&ED25519, key.as_bytes())
        .verify(&payload, &sig_bytes)
        .map_err(|_| UpdateError::InvalidSignature)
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

fn cmp_semver_precedence(lhs: &semver::Version, rhs: &semver::Version) -> Ordering {
    let mut lhs_core = lhs.clone();
    lhs_core.build = semver::BuildMetadata::EMPTY;
    let mut rhs_core = rhs.clone();
    rhs_core.build = semver::BuildMetadata::EMPTY;
    lhs_core.cmp(&rhs_core)
}

/// Applique la politique anti-downgrade, de canal, de compatibilité minimale et de plateforme.
///
/// # Errors
/// Retourne [`UpdateError`] si la mise à jour candidate enfreint la politique locale.
pub fn enforce_update_policy(
    manifest: &ReleaseManifest,
    policy: &UpdatePolicy,
) -> Result<(), UpdateError> {
    manifest.validate()?;
    if manifest.platform != policy.target_platform {
        return Err(UpdateError::PlatformMismatch {
            expected: policy.target_platform.clone(),
            actual: manifest.platform.clone(),
        });
    }
    if manifest.channel == ReleaseChannel::Stable && !manifest.version.pre.is_empty() {
        return Err(UpdateError::PrereleaseRejectedOnStable {
            version: manifest.version.clone(),
        });
    }
    if policy.allowed_channel == ReleaseChannel::Stable
        && manifest.channel != ReleaseChannel::Stable
    {
        return Err(UpdateError::ChannelMismatch {
            expected: ReleaseChannel::Stable,
            actual: manifest.channel,
        });
    }
    if let Some(min_compat) = &manifest.min_compatible_version
        && cmp_semver_precedence(&policy.current_version, min_compat) == Ordering::Less
    {
        return Err(UpdateError::BelowMinCompatibleVersion {
            current: policy.current_version.clone(),
            min_compatible: min_compat.clone(),
        });
    }
    match cmp_semver_precedence(&manifest.version, &policy.current_version) {
        Ordering::Less => {
            return Err(UpdateError::DowngradeRejected {
                current: policy.current_version.clone(),
                candidate: manifest.version.clone(),
            });
        }
        Ordering::Equal if !policy.allow_reinstall => {
            return Err(UpdateError::SameVersionRejected {
                version: manifest.version.clone(),
            });
        }
        Ordering::Equal | Ordering::Greater => {}
    }
    Ok(())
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
pub fn compute_file_sha256_streaming(path: &Path) -> Result<(u64, String), UpdateError> {
    let mut file = File::open(path).map_err(|source| UpdateError::Io {
        operation: "open_for_sha256",
        source,
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; STREAM_BUFFER_BYTES].into_boxed_slice();
    let mut total_bytes: u64 = 0;
    loop {
        let read = file.read(&mut buffer).map_err(|source| UpdateError::Io {
            operation: "read_for_sha256",
            source,
        })?;
        if read == 0 {
            break;
        }
        let chunk = buffer
            .get(..read)
            .ok_or_else(|| UpdateError::InvalidTargetPath(String::from("lecture hors bornes")))?;
        hasher.update(chunk);
        let read_u64 = u64::try_from(read)
            .map_err(|_| UpdateError::InvalidTargetPath(String::from("taille de lecture u64")))?;
        total_bytes = total_bytes
            .checked_add(read_u64)
            .ok_or_else(|| UpdateError::InvalidTargetPath(String::from("dépassement taille")))?;
    }
    Ok((total_bytes, hex::encode(hasher.finalize())))
}

/// Vérifie la taille exacte et l'empreinte SHA-256 d'un fichier déjà présent sur disque.
///
/// # Errors
/// Retourne [`UpdateError::SizeMismatch`], [`UpdateError::ChecksumMismatch`] ou [`UpdateError::Io`].
pub fn verify_file_digest_and_size(
    path: &Path,
    expected_size: u64,
    expected_sha256_hex: &str,
) -> Result<(), UpdateError> {
    let _ = parse_sha256_hex(expected_sha256_hex)?;
    let (actual_bytes, actual_sha256) = compute_file_sha256_streaming(path)?;
    if actual_bytes != expected_size {
        return Err(UpdateError::SizeMismatch {
            expected_bytes: expected_size,
            actual_bytes,
        });
    }
    if actual_sha256 != expected_sha256_hex {
        return Err(UpdateError::ChecksumMismatch {
            expected_sha256: expected_sha256_hex.to_owned(),
            actual_sha256,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_conflicting_duplicate_key_ids_and_bad_signature_length() {
        let manifest = ReleaseManifest {
            schema_version: 1,
            version: semver::Version::new(0, 2, 0),
            channel: ReleaseChannel::Stable,
            platform: String::from("x86_64-unknown-linux-gnu"),
            asset_url: String::from("https://releases.ovpt.example/app.tar.gz"),
            sha256: "b".repeat(64),
            size_bytes: 42,
            min_compatible_version: None,
        };
        let k1a = TrustedPublicKey::from_bytes("dup", [1_u8; 32]).expect("k1a");
        let k1b = TrustedPublicKey::from_bytes("dup", [2_u8; 32]).expect("k1b");
        let sig = DetachedSignature {
            key_id: String::from("dup"),
            signature_base64: BASE64_STANDARD.encode([0_u8; 64]),
        };
        assert!(matches!(
            verify_manifest_signature(&manifest, &sig, &[k1a.clone(), k1b]),
            Err(UpdateError::InvalidPublicKey(_))
        ));

        let bad_len_sig = DetachedSignature {
            key_id: String::from("dup"),
            signature_base64: BASE64_STANDARD.encode([0_u8; 32]),
        };
        assert!(matches!(
            verify_manifest_signature(&manifest, &bad_len_sig, &[k1a]),
            Err(UpdateError::InvalidSignatureEncoding(_))
        ));
    }
}
