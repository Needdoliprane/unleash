// SPDX-License-Identifier: Apache-2.0
//! Téléchargement HTTP(S) borné en taille et en temps avec calcul SHA-256 à la volée (`Q-16`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;

use crate::error::UpdateError;
use crate::manifest::{ReleaseManifest, parse_and_validate_base_url};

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
    #[must_use]
    pub const fn with_loopback_http_for_tests(mut self, allow: bool) -> Self {
        self.allow_insecure_loopback_http = allow;
        self
    }

    /// Valide les bornes strictes de configuration avant tout transport réseau.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidDownloadConfig`] si `max_bytes == 0` ou si un délai est nul.
    pub fn validate(&self) -> Result<(), UpdateError> {
        if self.max_bytes == 0 {
            return Err(UpdateError::InvalidDownloadConfig(String::from(
                "max_bytes doit être strictement positif",
            )));
        }
        if self.connect_timeout.is_zero() {
            return Err(UpdateError::InvalidDownloadConfig(String::from(
                "connect_timeout doit être non nul",
            )));
        }
        if self.request_timeout.is_zero() {
            return Err(UpdateError::InvalidDownloadConfig(String::from(
                "request_timeout doit être non nul",
            )));
        }
        Ok(())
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

    /// Consomme la garde et conserve le chemin sur disque sans suppression au `Drop`.
    ///
    /// # Errors
    /// Retourne [`UpdateError::Io`] si la persistance du chemin échoue.
    pub fn persist(self, target_path: &Path) -> Result<(), UpdateError> {
        self.temp_path
            .persist(target_path)
            .map_err(|err| UpdateError::Io {
                operation: "persist_staged_artifact",
                source: err.error,
            })?;
        Ok(())
    }
}

/// Valide l'URL de l'artefact en refusant tout schéma non HTTPS (hors loopback autorisé),
/// les informations d'authentification dans l'autorité et les fragments.
///
/// # Errors
/// Retourne [`UpdateError::InsecureUrlRejected`] ou [`UpdateError::InvalidManifest`].
pub fn validate_asset_url(
    raw_url: &str,
    allow_insecure_loopback_http: bool,
) -> Result<url::Url, UpdateError> {
    let parsed = parse_and_validate_base_url(raw_url)?;
    let Some(host) = parsed.host() else {
        return Err(UpdateError::InsecureUrlRejected(String::from(
            "hôte manquant dans l'URL",
        )));
    };
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" => {
            let is_loopback = match host {
                url::Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
                url::Host::Ipv4(ip) => ip.is_loopback(),
                url::Host::Ipv6(ip) => ip.is_loopback(),
            };
            if allow_insecure_loopback_http && is_loopback {
                Ok(parsed)
            } else {
                Err(UpdateError::InsecureUrlRejected(raw_url.to_owned()))
            }
        }
        _ => Err(UpdateError::InsecureUrlRejected(raw_url.to_owned())),
    }
}

async fn create_staging_file(
    staging_dir: PathBuf,
) -> Result<(tokio::fs::File, tempfile::TempPath), UpdateError> {
    let named = tokio::task::spawn_blocking(move || tempfile::NamedTempFile::new_in(&staging_dir))
        .await
        .map_err(|e| UpdateError::Transport(format!("tâche de staging interrompue : {e}")))?
        .map_err(|source| UpdateError::Io {
            operation: "create_staging_temp",
            source,
        })?;
    let (std_file, temp_path) = named.into_parts();
    Ok((tokio::fs::File::from_std(std_file), temp_path))
}

async fn stream_response_to_staging(
    mut response: reqwest::Response,
    manifest: &ReleaseManifest,
    config: &DownloadConfig,
) -> Result<StagedArtifact, UpdateError> {
    let (mut file, temp_path) = create_staging_file(config.staging_dir.clone()).await?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| UpdateError::Transport(e.to_string()))?
    {
        let chunk_len = u64::try_from(chunk.len()).map_err(|_| UpdateError::DownloadTooLarge {
            observed_bytes: u64::MAX,
            max_bytes: config.max_bytes,
        })?;
        downloaded = downloaded
            .checked_add(chunk_len)
            .ok_or(UpdateError::DownloadTooLarge {
                observed_bytes: u64::MAX,
                max_bytes: config.max_bytes,
            })?;
        if downloaded > config.max_bytes {
            return Err(UpdateError::DownloadTooLarge {
                observed_bytes: downloaded,
                max_bytes: config.max_bytes,
            });
        }
        if downloaded > manifest.size_bytes {
            return Err(UpdateError::SizeMismatch {
                expected_bytes: manifest.size_bytes,
                actual_bytes: downloaded,
            });
        }
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|source| UpdateError::Io {
                operation: "write_staging_chunk",
                source,
            })?;
    }

    file.flush().await.map_err(|source| UpdateError::Io {
        operation: "flush_staging_file",
        source,
    })?;
    file.sync_all().await.map_err(|source| UpdateError::Io {
        operation: "sync_staging_file",
        source,
    })?;
    drop(file);

    if downloaded != manifest.size_bytes {
        return Err(UpdateError::SizeMismatch {
            expected_bytes: manifest.size_bytes,
            actual_bytes: downloaded,
        });
    }

    let actual_sha256 = hex::encode(hasher.finalize());
    if actual_sha256 != manifest.sha256 {
        return Err(UpdateError::ChecksumMismatch {
            expected_sha256: manifest.sha256.clone(),
            actual_sha256,
        });
    }

    Ok(StagedArtifact::new(temp_path, downloaded, actual_sha256))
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
    manifest: &ReleaseManifest,
    config: &DownloadConfig,
) -> Result<StagedArtifact, UpdateError> {
    config.validate()?;
    manifest.validate()?;
    if manifest.size_bytes > config.max_bytes {
        return Err(UpdateError::DownloadTooLarge {
            observed_bytes: manifest.size_bytes,
            max_bytes: config.max_bytes,
        });
    }
    let url = validate_asset_url(&manifest.asset_url, config.allow_insecure_loopback_http)?;
    let https_only = url.scheme() == "https";

    let client = reqwest::Client::builder()
        .tls_backend_rustls()
        .https_only(https_only)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(config.connect_timeout)
        .timeout(config.request_timeout)
        .build()
        .map_err(|e| UpdateError::Transport(e.to_string()))?;

    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| UpdateError::Transport(e.to_string()))?;

    if !response.status().is_success() {
        return Err(UpdateError::HttpStatus {
            status: response.status().as_u16(),
        });
    }

    if let Some(content_length) = response.content_length() {
        if content_length > config.max_bytes {
            return Err(UpdateError::DownloadTooLarge {
                observed_bytes: content_length,
                max_bytes: config.max_bytes,
            });
        }
        if content_length != manifest.size_bytes {
            return Err(UpdateError::SizeMismatch {
                expected_bytes: manifest.size_bytes,
                actual_bytes: content_length,
            });
        }
    }

    stream_response_to_staging(response, manifest, config).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_rejects_credentials_and_non_https_schemes() {
        assert!(validate_asset_url("https://releases.ovpt.example/app.bin", false).is_ok());
        assert!(matches!(
            validate_asset_url("https://user:pass@releases.ovpt.example/app.bin", false),
            Err(UpdateError::InsecureUrlRejected(_))
        ));
        assert!(matches!(
            validate_asset_url("file:///tmp/app.bin", true),
            Err(UpdateError::InsecureUrlRejected(_))
        ));
        assert!(matches!(
            validate_asset_url("http://127.0.0.1:8080/app.bin", false),
            Err(UpdateError::InsecureUrlRejected(_))
        ));
        assert!(validate_asset_url("http://127.0.0.1:8080/app.bin", true).is_ok());
        assert!(validate_asset_url("http://[::1]:8080/app.bin", true).is_ok());
    }
}
