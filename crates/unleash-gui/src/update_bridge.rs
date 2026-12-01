// SPDX-License-Identifier: Apache-2.0
//! Pont hôte desktop de vérification et d'application signées des mises à jour (`REQ-DIST-003`).
//!
//! Délègue 100 % de la vérification Ed25519 (RFC 8785), de la politique `SemVer`/canal/plateforme,
//! du téléchargement borné sans redirection avec contrôle SHA-256 en streaming et de l'échange
//! atomique avec retour arrière à la crate `unleash-update`. Aucune logique métier dans le renderer.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use unleash_update::{
    DownloadConfig, ReleaseChannel, SignedReleaseManifest, TrustedPublicKey, UpdateError,
    UpdatePolicy, download_verified_artifact, enforce_update_policy, execute_signed_update,
    validate_asset_url, verify_signed_manifest, verify_signed_manifest_for_policy,
};

use crate::errors::GuiError;

/// Taille maximale autorisée pour le JSON d'un manifeste de release signé (256 Kio).
pub const MAX_GUI_MANIFEST_BYTES: u64 = 256 * 1024;

/// Plafond maximal par défaut pour le téléchargement d'un artefact (256 Mio).
pub const DEFAULT_GUI_MAX_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;

/// Délai par défaut en millisecondes d'une requête de mise à jour.
pub const DEFAULT_GUI_UPDATE_TIMEOUT_MS: u64 = 30_000;

/// Requête fermée envoyée par la `WebView` à `gui_check_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuiUpdateCheckRequest {
    /// URL HTTPS du manifeste signé (`http://127.0.0.1:<port>/...` admis pour tests locaux).
    pub manifest_url: String,
    /// Clé publique Ed25519 de confiance encodée en hexadécimal (64 caractères).
    pub public_key_hex: String,
    /// Identifiant de clé attendu (`signature.key_id`), optionnel.
    #[serde(default)]
    pub key_id: Option<String>,
    /// Canal autorisé (`stable` par défaut).
    #[serde(default)]
    pub channel: Option<ReleaseChannel>,
    /// Version `SemVer` courante à comparer (défaut : version compilée de l'hôte).
    #[serde(default)]
    pub current_version: Option<String>,
    /// Triple plateforme cible optionnel (défaut : plateforme courante).
    #[serde(default)]
    pub platform: Option<String>,
    /// Délai réseau maximal en millisecondes (défaut : `30_000`).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Statut de disponibilité retourné par [`check_release_update`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuiUpdateCheckStatus {
    /// L'installation correspond déjà à la version signée du manifeste.
    UpToDate,
    /// Une version strictement supérieure et signée est disponible.
    UpdateAvailable,
}

/// Réponse fermée retournée par [`check_release_update`] et `gui_check_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuiUpdateCheckResponse {
    /// Disponibilité observée (`up_to_date` ou `update_available`).
    pub status: GuiUpdateCheckStatus,
    /// Version `SemVer` courante.
    pub current_version: String,
    /// Version `SemVer` signée dans le manifeste.
    pub target_version: String,
    /// Identifiant de clé Ed25519 vérifié.
    pub key_id: String,
    /// URL vérifiée de l'artefact.
    pub artifact_url: String,
    /// Empreinte SHA-256 attendue de l'artefact.
    pub artifact_sha256: String,
}

/// Requête fermée envoyée par la `WebView` à `gui_apply_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuiUpdateApplyRequest {
    /// URL HTTPS du manifeste signé (`http://127.0.0.1:<port>/...` admis pour tests locaux).
    pub manifest_url: String,
    /// Clé publique Ed25519 de confiance encodée en hexadécimal (64 caractères).
    pub public_key_hex: String,
    /// Chemin du binaire cible à remplacer atomiquement.
    pub target_bin: PathBuf,
    /// Identifiant de clé attendu (`signature.key_id`), optionnel.
    #[serde(default)]
    pub key_id: Option<String>,
    /// Canal autorisé (`stable` par défaut).
    #[serde(default)]
    pub channel: Option<ReleaseChannel>,
    /// Version `SemVer` courante à comparer (défaut : version compilée de l'hôte).
    #[serde(default)]
    pub current_version: Option<String>,
    /// Triple plateforme cible optionnel (défaut : plateforme courante).
    #[serde(default)]
    pub platform: Option<String>,
    /// Si `true`, valide signature, téléchargement et SHA-256 sans muter `target_bin`.
    #[serde(default)]
    pub dry_run: bool,
    /// Délai réseau maximal en millisecondes (défaut : `30_000`).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Statut d'exécution retourné par [`apply_release_update`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuiUpdateApplyStatus {
    /// Remplacement atomique effectué et vérifié.
    Applied,
    /// Vérification et téléchargement validés sans modification sur disque.
    DryRun,
}

/// Réponse fermée retournée par [`apply_release_update`] et `gui_apply_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuiUpdateApplyResponse {
    /// Statut d'exécution (`applied` ou `dry_run`).
    pub status: GuiUpdateApplyStatus,
    /// Version `SemVer` précédemment installée.
    pub current_version: String,
    /// Version `SemVer` cible vérifiée ou appliquée.
    pub target_version: String,
    /// Identifiant de clé Ed25519 vérifié.
    pub key_id: String,
    /// URL vérifiée de l'artefact.
    pub artifact_url: String,
    /// Empreinte SHA-256 vérifiée de l'artefact.
    pub artifact_sha256: String,
    /// Chemin du binaire cible.
    pub target_bin: String,
    /// Indique si aucun fichier cible n'a été modifié (`dry_run`).
    pub dry_run: bool,
    /// Indique si la sauvegarde de rollback a été nettoyée après confirmation.
    pub backup_cleaned: bool,
}

/// Retourne le triple canonique de la plateforme d'exécution courante.
#[must_use]
pub fn current_platform_triple() -> String {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => String::from("aarch64-apple-darwin"),
        ("x86_64", "macos") => String::from("x86_64-apple-darwin"),
        ("aarch64", "linux") => String::from("aarch64-unknown-linux-gnu"),
        ("x86_64", "linux") => String::from("x86_64-unknown-linux-gnu"),
        ("x86_64", "windows") => String::from("x86_64-pc-windows-msvc"),
        ("aarch64", "windows") => String::from("aarch64-pc-windows-msvc"),
        (arch, os) => format!("{arch}-unknown-{os}"),
    }
}

fn parse_public_key_hex(raw: &str) -> Result<[u8; 32], GuiError> {
    if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(GuiError::InvalidInput {
            detail: String::from(
                "public_key_hex doit contenir exactement 64 chiffres hexadécimaux (32 octets Ed25519)",
            ),
        });
    }
    let decoded = hex::decode(raw).map_err(|err| GuiError::InvalidInput {
        detail: format!("public_key_hex invalide : {err}"),
    })?;
    decoded.try_into().map_err(|_| GuiError::InvalidInput {
        detail: String::from("public_key_hex doit décoder exactement 32 octets"),
    })
}

fn parse_current_version(raw: Option<&str>) -> Result<semver::Version, GuiError> {
    let source = raw.unwrap_or(env!("CARGO_PKG_VERSION"));
    semver::Version::parse(source).map_err(|err| GuiError::InvalidInput {
        detail: format!("current_version '{source}' n'est pas un SemVer valide : {err}"),
    })
}

fn resolve_platform(explicit: Option<&str>) -> Result<String, GuiError> {
    match explicit {
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() || trimmed != value {
                return Err(GuiError::InvalidInput {
                    detail: String::from("platform ne doit pas être vide ni entouré d'espaces"),
                });
            }
            Ok(trimmed.to_owned())
        }
        None => Ok(current_platform_triple()),
    }
}

fn resolve_timeout(timeout_ms: Option<u64>) -> Duration {
    let ms = timeout_ms
        .unwrap_or(DEFAULT_GUI_UPDATE_TIMEOUT_MS)
        .clamp(100, 300_000);
    Duration::from_millis(ms)
}

fn build_trusted_key(
    explicit_key_id: Option<&str>,
    signed: &SignedReleaseManifest,
    pub_bytes: [u8; 32],
) -> Result<TrustedPublicKey, GuiError> {
    let key_id = explicit_key_id.unwrap_or(&signed.signature.key_id);
    TrustedPublicKey::from_bytes(key_id, pub_bytes).map_err(GuiError::Update)
}

async fn fetch_signed_manifest(
    manifest_url: &str,
    timeout: Duration,
) -> Result<(SignedReleaseManifest, bool), GuiError> {
    let parsed_url = validate_asset_url(manifest_url, true)?;
    let allow_loopback_http = parsed_url.scheme() == "http";
    let connect_timeout = timeout
        .min(Duration::from_secs(5))
        .max(Duration::from_millis(100));

    let client = reqwest::Client::builder()
        .tls_backend_rustls()
        .https_only(!allow_loopback_http)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .build()
        .map_err(|err| GuiError::Update(UpdateError::Transport(err.to_string())))?;

    let mut response = client
        .get(parsed_url)
        .send()
        .await
        .map_err(|err| GuiError::Update(UpdateError::Transport(err.to_string())))?;

    if !response.status().is_success() {
        return Err(GuiError::Update(UpdateError::HttpStatus {
            status: response.status().as_u16(),
        }));
    }

    if let Some(content_length) = response.content_length()
        && content_length > MAX_GUI_MANIFEST_BYTES
    {
        return Err(GuiError::Update(UpdateError::DownloadTooLarge {
            observed_bytes: content_length,
            max_bytes: MAX_GUI_MANIFEST_BYTES,
        }));
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| GuiError::Update(UpdateError::Transport(err.to_string())))?
    {
        let next_len = body.len().checked_add(chunk.len()).ok_or(GuiError::Update(
            UpdateError::DownloadTooLarge {
                observed_bytes: u64::MAX,
                max_bytes: MAX_GUI_MANIFEST_BYTES,
            },
        ))?;
        let next_len_u64 = u64::try_from(next_len).unwrap_or(u64::MAX);
        if next_len_u64 > MAX_GUI_MANIFEST_BYTES {
            return Err(GuiError::Update(UpdateError::DownloadTooLarge {
                observed_bytes: next_len_u64,
                max_bytes: MAX_GUI_MANIFEST_BYTES,
            }));
        }
        body.extend_from_slice(&chunk);
    }

    let raw = std::str::from_utf8(&body).map_err(|err| {
        GuiError::Update(UpdateError::InvalidManifest(format!(
            "manifeste non UTF-8 : {err}"
        )))
    })?;
    let signed = SignedReleaseManifest::parse_strict_json(raw)?;
    Ok((signed, allow_loopback_http))
}

fn inspect_target_bin(target_path: &Path) -> Result<PathBuf, UpdateError> {
    let parent = target_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            UpdateError::InvalidTargetPath(String::from(
                "target_bin doit contenir un répertoire parent explicite",
            ))
        })?;
    let meta = match fs::symlink_metadata(target_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(UpdateError::TargetNotFound(target_path.to_path_buf()));
        }
        Err(source) => {
            return Err(UpdateError::Io {
                operation: "stat_target_bin",
                source,
            });
        }
    };
    if !meta.file_type().is_file() {
        return Err(UpdateError::InvalidTargetPath(format!(
            "{} doit être un fichier régulier (liens symboliques et répertoires refusés)",
            target_path.display()
        )));
    }
    Ok(parent.to_path_buf())
}

/// Vérifie la signature Ed25519 et la politique de mise à jour via `unleash-update` sans rien écrire.
///
/// # Errors
/// Retourne [`GuiError::InvalidInput`] ou [`GuiError::Update`] en cas de paramètre invalide,
/// signature non vérifiée, downgrade `SemVer` ou erreur de transport.
///
/// # Cancellation safety
/// Lecture réseau pure sans effet durable sur disque.
pub async fn check_release_update(
    request: &GuiUpdateCheckRequest,
) -> Result<GuiUpdateCheckResponse, GuiError> {
    let pub_bytes = parse_public_key_hex(&request.public_key_hex)?;
    let current_version = parse_current_version(request.current_version.as_deref())?;
    let platform = resolve_platform(request.platform.as_deref())?;
    let timeout = resolve_timeout(request.timeout_ms);
    let channel = request.channel.unwrap_or(ReleaseChannel::Stable);

    let (signed, allow_loopback_http) =
        fetch_signed_manifest(&request.manifest_url, timeout).await?;
    let trusted_key = build_trusted_key(request.key_id.as_deref(), &signed, pub_bytes)?;

    verify_signed_manifest(&signed, &[trusted_key])?;
    let _ = validate_asset_url(&signed.manifest.asset_url, allow_loopback_http)?;

    let policy = UpdatePolicy::new(current_version.clone(), platform, channel);
    let status = match enforce_update_policy(&signed.manifest, &policy) {
        Ok(()) => GuiUpdateCheckStatus::UpdateAvailable,
        Err(UpdateError::SameVersionRejected { .. }) => GuiUpdateCheckStatus::UpToDate,
        Err(err) => return Err(GuiError::Update(err)),
    };

    Ok(GuiUpdateCheckResponse {
        status,
        current_version: current_version.to_string(),
        target_version: signed.manifest.version.to_string(),
        key_id: signed.signature.key_id,
        artifact_url: signed.manifest.asset_url,
        artifact_sha256: signed.manifest.sha256,
    })
}

/// Vérifie, télécharge en flux borné sans redirection et applique atomiquement une mise à jour
/// signée via `unleash-update` (ou s'arrête avant écriture si `dry_run == true`).
///
/// # Errors
/// Retourne [`GuiError::InvalidInput`] ou [`GuiError::Update`] sans modifier la cible avant
/// validation cryptographique et d'empreinte complète.
///
/// # Cancellation safety
/// Annuler le `Future` avant l'échange atomique supprime le fichier de staging temporaire et laisse
/// `target_bin` intact.
pub async fn apply_release_update(
    request: &GuiUpdateApplyRequest,
) -> Result<GuiUpdateApplyResponse, GuiError> {
    let pub_bytes = parse_public_key_hex(&request.public_key_hex)?;
    let current_version = parse_current_version(request.current_version.as_deref())?;
    let platform = resolve_platform(request.platform.as_deref())?;
    let timeout = resolve_timeout(request.timeout_ms);
    let channel = request.channel.unwrap_or(ReleaseChannel::Stable);

    let target_for_check = request.target_bin.clone();
    let target_parent = tokio::task::spawn_blocking(move || inspect_target_bin(&target_for_check))
        .await
        .map_err(|err| {
            GuiError::Update(UpdateError::Transport(format!(
                "tâche de validation cible interrompue : {err}"
            )))
        })??;

    let (signed, allow_loopback_http) =
        fetch_signed_manifest(&request.manifest_url, timeout).await?;
    let trusted_key = build_trusted_key(request.key_id.as_deref(), &signed, pub_bytes)?;
    let policy = UpdatePolicy::new(current_version.clone(), platform, channel);

    verify_signed_manifest_for_policy(&signed, std::slice::from_ref(&trusted_key), &policy)?;

    let connect_timeout = timeout
        .min(Duration::from_secs(5))
        .max(Duration::from_millis(100));

    if request.dry_run {
        let staging_tempdir = tokio::task::spawn_blocking(tempfile::tempdir)
            .await
            .map_err(|err| {
                GuiError::Update(UpdateError::Transport(format!(
                    "tâche de staging dry-run interrompue : {err}"
                )))
            })?
            .map_err(|source| {
                GuiError::Update(UpdateError::Io {
                    operation: "create_gui_dry_run_staging",
                    source,
                })
            })?;
        let mut config =
            DownloadConfig::new(staging_tempdir.path(), DEFAULT_GUI_MAX_ARTIFACT_BYTES)
                .with_loopback_http_for_tests(allow_loopback_http);
        config.connect_timeout = connect_timeout;
        config.request_timeout = timeout;

        let staged = download_verified_artifact(&signed.manifest, &config).await?;
        let verified_sha256 = staged.sha256().to_owned();
        drop(staged);
        drop(staging_tempdir);

        return Ok(GuiUpdateApplyResponse {
            status: GuiUpdateApplyStatus::DryRun,
            current_version: current_version.to_string(),
            target_version: signed.manifest.version.to_string(),
            key_id: signed.signature.key_id,
            artifact_url: signed.manifest.asset_url,
            artifact_sha256: verified_sha256,
            target_bin: request.target_bin.display().to_string(),
            dry_run: true,
            backup_cleaned: false,
        });
    }

    let mut config = DownloadConfig::new(target_parent, DEFAULT_GUI_MAX_ARTIFACT_BYTES)
        .with_loopback_http_for_tests(allow_loopback_http);
    config.connect_timeout = connect_timeout;
    config.request_timeout = timeout;

    let receipt = execute_signed_update(
        &signed,
        &[trusted_key],
        &policy,
        &config,
        &request.target_bin,
        |_installed_path| Ok(()),
    )
    .await?;

    Ok(GuiUpdateApplyResponse {
        status: GuiUpdateApplyStatus::Applied,
        current_version: current_version.to_string(),
        target_version: signed.manifest.version.to_string(),
        key_id: signed.signature.key_id,
        artifact_url: signed.manifest.asset_url,
        artifact_sha256: receipt.installed_sha256,
        target_bin: receipt.target_path.display().to_string(),
        dry_run: false,
        backup_cleaned: receipt.backup_cleaned,
    })
}

/// Commande Tauri `gui_check_update` : vérifie un manifeste signé via `unleash-update`.
///
/// # Errors
/// Propage [`check_release_update`].
#[tauri::command]
pub async fn gui_check_update(
    input: GuiUpdateCheckRequest,
) -> Result<GuiUpdateCheckResponse, GuiError> {
    check_release_update(&input).await
}

/// Commande Tauri `gui_apply_update` : vérifie, télécharge et applique une mise à jour signée.
///
/// # Errors
/// Propage [`apply_release_update`].
#[tauri::command]
pub async fn gui_apply_update(
    input: GuiUpdateApplyRequest,
) -> Result<GuiUpdateApplyResponse, GuiError> {
    apply_release_update(&input).await
}
