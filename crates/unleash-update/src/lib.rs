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

pub mod apply;
pub mod download;
pub mod error;
pub mod manifest;
pub mod verify;

pub use apply::{
    OrphanReconciliation, UpdateReceipt, apply_atomic_update, apply_atomic_update_with_timestamp,
    inspect_orphan_rollbacks, reconcile_orphan_rollbacks,
};
pub use download::{
    DownloadConfig, StagedArtifact, download_verified_artifact, validate_asset_url,
};
pub use error::UpdateError;
pub use manifest::{
    DetachedSignature, MANIFEST_SCHEMA_VERSION, ReleaseChannel, ReleaseManifest,
    SignedReleaseManifest, TrustedPublicKey,
};
pub use verify::{
    UpdatePolicy, compute_file_sha256_streaming, enforce_update_policy,
    verify_file_digest_and_size, verify_manifest_signature, verify_signed_manifest,
    verify_signed_manifest_for_policy,
};
