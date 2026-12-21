// SPDX-License-Identifier: Apache-2.0
//! # unleash-update
//!
//! Responsabilité exclusive : Vérification cryptographique des manifestes de release signés
//! (Ed25519 sur JSON canonique RFC 8785), politique anti-downgrade et de canal, téléchargement
//! borné avec vérification SHA-256 en streaming, échange atomique de binaire/bundle avec sauvegarde
//! préalable, retour arrière atomique automatique et réconciliation des rollbacks orphelins (`Q-16`, `ADR-14`).
//!
//! ## Dépendances admises
//! - `ring`, `sha2`, `hex`, `base64` pour la cryptographie et les empreintes.
//! - `serde`, `serde_json`, `serde_jcs`, `semver`, `url`, `thiserror`, `tracing` pour le modèle fermé.
//! - `reqwest` (`default-features = false`, `rustls`), `tokio`, `tempfile` pour le téléchargement borné et l'échange.
//! - **Aucune** dépendance à `rusqlite`, `sqlx`, `unleash-store`, `unleash-daemon` ou `unleash-client` :
//!   les mises à jour s'exécutent uniquement sur commande explicite de l'utilisateur, hors protocole daemon.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::path::Path;

pub mod apply;
pub mod download;
pub mod error;
pub mod manifest;
pub mod verify;

pub use apply::{
    MAX_EXEC_VERIFY_TIMEOUT, MIN_EXEC_VERIFY_TIMEOUT, OrphanReconciliation, UpdateReceipt,
    apply_atomic_update, apply_atomic_update_with_timestamp, inspect_orphan_rollbacks,
    reconcile_orphan_rollbacks, verify_executable_post_swap,
};
pub use download::{
    DownloadConfig, StagedArtifact, download_verified_artifact, validate_asset_url,
};
pub use error::UpdateError;
pub use manifest::{
    DetachedSignature, MANIFEST_SCHEMA_VERSION, RELEASE_MANIFEST_SIGNATURE_DOMAIN, ReleaseChannel,
    ReleaseManifest, SignedReleaseManifest, TrustedPublicKey, parse_calver_tag,
    parse_release_version,
};
pub use verify::{
    UpdatePolicy, compute_file_sha256_streaming, enforce_update_policy,
    verify_file_digest_and_size, verify_manifest_signature, verify_signed_manifest,
    verify_signed_manifest_for_policy,
};

/// Exécute le pipeline complet de mise à jour signée : vérification Ed25519 et politique,
/// téléchargement borné avec contrôle SHA-256 en streaming, échange atomique, vérification
/// post-échange et retour arrière automatique en cas d'échec.
///
/// # Errors
/// Retourne [`UpdateError`] à la première étape en défaut sans jamais modifier la cible avant
/// validation complète du manifeste et de l'artefact.
///
/// # Cancellation safety
/// Annuler ce `Future` pendant la vérification ou le téléchargement supprime le fichier de staging
/// temporaire et laisse la cible intacte.
pub async fn execute_signed_update<F>(
    signed: &SignedReleaseManifest,
    trusted_keys: &[TrustedPublicKey],
    policy: &UpdatePolicy,
    download_config: &DownloadConfig,
    target_path: &Path,
    health_check: F,
) -> Result<UpdateReceipt, UpdateError>
where
    F: FnOnce(&Path) -> Result<(), String> + Send + 'static,
{
    download_config.validate()?;
    verify_signed_manifest_for_policy(signed, trusted_keys, policy)?;
    let staged = download_verified_artifact(&signed.manifest, download_config).await?;
    let target = target_path.to_path_buf();
    let expected_sha256 = signed.manifest.sha256.clone();
    tokio::task::spawn_blocking(move || {
        apply_atomic_update(&target, staged.path(), &expected_sha256, health_check)
    })
    .await
    .map_err(|e| UpdateError::Transport(format!("tâche d'échange atomique interrompue : {e}")))?
}
