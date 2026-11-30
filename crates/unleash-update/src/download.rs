// SPDX-License-Identifier: Apache-2.0
//! Téléchargement HTTP(S) borné en taille et en temps avec calcul SHA-256 à la volée (`Q-16`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::UpdateError;
use crate::manifest::ReleaseManifest;

/// Configuration bornée du téléchargement d'un artefact de mise à jour.
#[derive(Debug, Clone)]
pub struct DownloadConfig {
    /// Répertoire de staging (doit se trouver sur le même système de fichiers que la cible).
    pub staging_dir: PathBuf,
    /// Borne maximale stricte d'octets acceptés pour l'artefact.
    pub max_bytes: u64,
    /// Délai maximal d'établissement de connexion TCP/TLS.
    pub connect_timeout: Duration,
    /// Délai maximal global pour la requête et le flux complet.
    pub request_timeout: Duration,
    /// Autorise `http://` uniquement vers une adresse loopback explicite (pour tests locaux).
    pub allow_insecure_loopback_http: bool,
}

impl DownloadConfig {
    /// Crée une configuration de téléchargement stricte (HTTPS exclusif par défaut).
    pub fn new(staging_dir: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            staging_dir: staging_dir.into(),
            max_bytes,
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(60),
            allow_insecure_loopback_http: false,
        }
    }

    /// Active l'autorisation de `http://` sur loopback uniquement (tests d'intégration).
    pub const fn with_loopback_http_for_tests(mut self, allow: bool) -> Self {
        self.allow_insecure_loopback_http = allow;
        self
    }
}

/// Artefact téléchargé en staging et vérifié (taille + SHA-256 exacts).
///
/// Nettoie automatiquement le fichier temporaire au `Drop` s'il n'a pas été déplacé par `apply`.
#[derive(Debug)]
pub struct StagedArtifact {
    temp_path: tempfile::TempPath,
    size_bytes: u64,
    sha256: String,
}

impl StagedArtifact {
    /// Construit un [`StagedArtifact`] depuis un chemin temporaire vérifié.
    #[allow(dead_code)]
    pub(crate) fn new(temp_path: tempfile::TempPath, size_bytes: u64, sha256: String) -> Self {
        Self {
            temp_path,
            size_bytes,
            sha256,
        }
    }

    /// Chemin sur disque du fichier temporaire vérifié.
    pub fn path(&self) -> &Path {
        self.temp_path.as_ref()
    }

    /// Taille vérifiée de l'artefact en octets.
    pub const fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    /// Empreinte SHA-256 hexadécimale vérifiée de l'artefact.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

/// Valide l'URL de l'artefact en refusant tout schéma non HTTPS (hors loopback autorisé).
///
/// # Errors
/// Retourne [`UpdateError::InsecureUrlRejected`] ou [`UpdateError::InvalidManifest`].
pub fn validate_asset_url(
    _raw_url: &str,
    _allow_insecure_loopback_http: bool,
) -> Result<url::Url, UpdateError> {
    Err(UpdateError::NotImplemented("validate_asset_url"))
}

/// Télécharge l'artefact du manifeste en streaming vers le répertoire de staging et vérifie taille et SHA-256.
///
/// # Errors
/// Retourne [`UpdateError`] en cas d'URL non sûre, dépassement de `max_bytes`, délai dépassé,
/// erreur HTTP/transport, divergence de taille ou divergence SHA-256.
///
/// # Cancellation safety
/// Annuler ou abandonner le `Future` supprime automatiquement le fichier temporaire incomplet via `Drop`
/// sans jamais modifier le binaire cible.
pub async fn download_verified_artifact(
    _manifest: &ReleaseManifest,
    _config: &DownloadConfig,
) -> Result<StagedArtifact, UpdateError> {
    Err(UpdateError::NotImplemented("download_verified_artifact"))
}
