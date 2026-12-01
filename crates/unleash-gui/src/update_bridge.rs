// SPDX-License-Identifier: Apache-2.0
//! Pont hôte desktop de vérification et d'application signées des mises à jour
//! (`ADR-14`, `Q-16`, `EXT-DIST`, `REQ-UI-014`).
//!
//! Tous les paramètres critiques de distribution (`manifest_url`, clés Ed25519 de confiance,
//! chemin cible `target_bin`, version courante, plateforme, politique loopback) sont épinglés
//! exclusivement dans l'hôte Rust via [`GuiUpdaterPolicy`] sur [`GuiAppState`]. La `WebView`
//! ne fournit que des options non critiques (`channel`, `dry_run`, `expected_target_version`).
//!
//! Note : la factorisation du téléchargement de manifeste dans `unleash-update` (`S1`/`M6`) est
//! volontairement différée hors périmètre Wave 4C pour rester strictement disjoint de
//! `crates/unleash-update/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use unleash_update::{
    DownloadConfig, ReleaseChannel, SignedReleaseManifest, TrustedPublicKey, UpdateError,
    UpdatePolicy, download_verified_artifact, enforce_update_policy, execute_signed_update,
    inspect_orphan_rollbacks, validate_asset_url, verify_signed_manifest,
    verify_signed_manifest_for_policy,
};

use crate::errors::GuiError;
use crate::state::GuiAppState;

/// Taille maximale autorisée pour le JSON d'un manifeste de release signé (256 Kio).
pub const MAX_GUI_MANIFEST_BYTES: u64 = 256 * 1024;

/// Plafond maximal par défaut pour le téléchargement d'un artefact (256 Mio).
pub const DEFAULT_GUI_MAX_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;

/// Délai par défaut en millisecondes d'une requête de mise à jour.
pub const DEFAULT_GUI_UPDATE_TIMEOUT_MS: u64 = 30_000;

/// Politique de mise à jour épinglée exclusivement côté hôte Rust (`ADR-14`, `Q-16`, `EXT-DIST`).
///
/// Aucun champ de cette politique n'est désérialisable ni modifiable depuis la `WebView`.
#[derive(Debug, Clone)]
pub struct GuiUpdaterPolicy {
    /// URL HTTPS du manifeste de release signé épinglée par l'hôte.
    pub manifest_url: String,
    /// Trousseau de clés publiques Ed25519 de confiance épinglées par l'hôte.
    pub trusted_keys: Vec<TrustedPublicKey>,
    /// Chemin du binaire cible épinglé par l'hôte.
    pub target_bin: PathBuf,
    /// Version `SemVer` courante épinglée par l'hôte (défaut : version compilée).
    pub current_version: semver::Version,
    /// Triple plateforme cible épinglé par l'hôte (défaut : plateforme courante).
    pub platform: String,
    /// Autorise `http://` sur loopback uniquement (toujours `false` par défaut en production).
    pub allow_insecure_loopback_http: bool,
    /// Délai réseau maximal par requête.
    pub timeout: Duration,
}

impl GuiUpdaterPolicy {
    /// Construit une politique hôte stricte (HTTPS exclusif par défaut, version courante du crate).
    ///
    /// # Errors
    /// Retourne [`GuiError::InvalidInput`] si `trusted_keys` est vide, si `manifest_url` est vide
    /// ou si la version compilée n'est pas un `SemVer` valide.
    pub fn new(
        manifest_url: impl Into<String>,
        trusted_keys: Vec<TrustedPublicKey>,
        target_bin: impl Into<PathBuf>,
    ) -> Result<Self, GuiError> {
        let manifest_url = manifest_url.into();
        if manifest_url.trim().is_empty() {
            return Err(GuiError::InvalidInput {
                detail: String::from("manifest_url hôte ne doit pas être vide"),
            });
        }
        if trusted_keys.is_empty() {
            return Err(GuiError::InvalidInput {
                detail: String::from(
                    "trusted_keys hôte doit contenir au moins une clé publique Ed25519",
                ),
            });
        }
        let current_version = semver::Version::parse(env!("CARGO_PKG_VERSION")).map_err(|err| {
            GuiError::InvalidInput {
                detail: format!("version compilée invalide : {err}"),
            }
        })?;
        Ok(Self {
            manifest_url,
            trusted_keys,
            target_bin: target_bin.into(),
            current_version,
            platform: current_platform_triple(),
            allow_insecure_loopback_http: false,
            timeout: Duration::from_millis(DEFAULT_GUI_UPDATE_TIMEOUT_MS),
        })
    }

    /// Remplace la version `SemVer` courante épinglée par l'hôte.
    #[must_use]
    pub fn with_current_version(mut self, version: semver::Version) -> Self {
        self.current_version = version;
        self
    }

    /// Remplace le triple plateforme cible épinglé par l'hôte.
    #[must_use]
    pub fn with_platform(mut self, platform: impl Into<String>) -> Self {
        self.platform = platform.into();
        self
    }

    /// Active explicitement `http://` sur loopback uniquement (tests locaux).
    #[must_use]
    pub const fn with_loopback_http_for_tests(mut self, allow: bool) -> Self {
        self.allow_insecure_loopback_http = allow;
        self
    }

    /// Configure le délai réseau maximal de la politique hôte.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

/// Requête fermée non critique envoyée par la `WebView` à `gui_check_update`.
///
/// Tous les paramètres critiques (`manifest_url`, clés Ed25519, version courante, cible) sont
/// épinglés dans [`GuiUpdaterPolicy`] côté hôte Rust et rejetés par `deny_unknown_fields` s'ils
/// proviennent de la `WebView`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct GuiUpdateCheckRequest {
    /// Canal de distribution souhaité (`"stable"` par défaut, ou `"beta"`).
    #[serde(default)]
    pub channel: Option<String>,
}

/// Statut de disponibilité retourné par [`check_release_update`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum GuiUpdateCheckStatus {
    /// L'installation correspond déjà à la version signée du manifeste.
    UpToDate,
    /// Une version strictement supérieure et signée est disponible.
    UpdateAvailable,
}

/// Réponse fermée retournée par [`check_release_update`] et `gui_check_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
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

/// Requête fermée non critique envoyée par la `WebView` à `gui_apply_update`.
///
/// Aucun chemin disque, clé publique, URL ni version courante n'est accepté depuis la `WebView`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct GuiUpdateApplyRequest {
    /// Canal de distribution souhaité (`"stable"` par défaut, ou `"beta"`).
    #[serde(default)]
    pub channel: Option<String>,
    /// Si `true`, valide signature, téléchargement et SHA-256 sans muter la cible hôte.
    #[serde(default)]
    pub dry_run: bool,
    /// Version cible `SemVer` optionnelle confirmée par l'utilisateur avant application.
    #[serde(default)]
    pub expected_target_version: Option<String>,
}

/// Statut d'exécution retourné par [`apply_release_update`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum GuiUpdateApplyStatus {
    /// Remplacement atomique effectué et vérifié.
    Applied,
    /// Vérification et téléchargement validés sans modification sur disque.
    DryRun,
}

/// Réponse fermée retournée par [`apply_release_update`] et `gui_apply_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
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

fn parse_channel(raw: Option<&str>) -> Result<ReleaseChannel, GuiError> {
    match raw {
        None | Some("stable") => Ok(ReleaseChannel::Stable),
        Some("beta") => Ok(ReleaseChannel::Beta),
        Some(other) => Err(GuiError::InvalidInput {
            detail: format!("canal de mise à jour invalide '{other}' (attendu : stable ou beta)"),
        }),
    }
}

fn parse_expected_target_version(raw: Option<&str>) -> Result<Option<semver::Version>, GuiError> {
    match raw {
        None => Ok(None),
        Some(value) => {
            semver::Version::parse(value)
                .map(Some)
                .map_err(|err| GuiError::InvalidInput {
                    detail: format!("expected_target_version '{value}' invalide : {err}"),
                })
        }
    }
}

async fn fetch_signed_manifest(
    policy: &GuiUpdaterPolicy,
) -> Result<SignedReleaseManifest, GuiError> {
    let parsed_url = validate_asset_url(&policy.manifest_url, policy.allow_insecure_loopback_http)?;
    let https_only = parsed_url.scheme() == "https";
    let timeout = policy
        .timeout
        .clamp(Duration::from_millis(100), Duration::from_secs(300));
    let connect_timeout = timeout
        .min(Duration::from_secs(5))
        .max(Duration::from_millis(100));

    let client = reqwest::Client::builder()
        .tls_backend_rustls()
        .https_only(https_only)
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
    Ok(signed)
}

struct TargetInspection {
    parent: PathBuf,
    was_executable: bool,
}

fn inspect_target_bin(target_path: &Path) -> Result<TargetInspection, UpdateError> {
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
    let orphans = inspect_orphan_rollbacks(target_path)?;
    if !orphans.is_empty() {
        return Err(UpdateError::OrphanRollbackPresent {
            backup_paths: orphans,
        });
    }
    #[cfg(unix)]
    let was_executable = {
        use std::os::unix::fs::PermissionsExt as _;
        (meta.permissions().mode() & 0o111) != 0
    };
    #[cfg(not(unix))]
    let was_executable = false;

    Ok(TargetInspection {
        parent: parent.to_path_buf(),
        was_executable,
    })
}

fn verify_installed_binary_post_swap(
    installed_path: &Path,
    require_executable: bool,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(installed_path)
        .map_err(|err| format!("stat post-échange impossible : {err}"))?;
    if !meta.file_type().is_file() {
        return Err(String::from(
            "la cible post-échange n'est pas un fichier régulier",
        ));
    }
    if meta.len() == 0 {
        return Err(String::from("la cible post-échange est vide"));
    }
    #[cfg(unix)]
    if require_executable {
        use std::os::unix::fs::PermissionsExt as _;
        if (meta.permissions().mode() & 0o111) == 0 {
            return Err(String::from(
                "les bits exécutables n'ont pas été préservés après échange",
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = require_executable;
    Ok(())
}

/// Vérifie la signature Ed25519 et la politique de mise à jour via `unleash-update` selon la
/// [`GuiUpdaterPolicy`] épinglée côté hôte, sans rien écrire sur disque.
///
/// # Errors
/// Retourne [`GuiError::InvalidInput`] ou [`GuiError::Update`] en cas de paramètre invalide,
/// signature non vérifiée, downgrade `SemVer` ou erreur de transport.
///
/// # Cancellation safety
/// Lecture réseau pure sans effet durable sur disque.
pub async fn check_release_update(
    host_policy: &GuiUpdaterPolicy,
    request: &GuiUpdateCheckRequest,
) -> Result<GuiUpdateCheckResponse, GuiError> {
    let channel = parse_channel(request.channel.as_deref())?;
    let signed = fetch_signed_manifest(host_policy).await?;

    verify_signed_manifest(&signed, &host_policy.trusted_keys)?;
    let _ = validate_asset_url(
        &signed.manifest.asset_url,
        host_policy.allow_insecure_loopback_http,
    )?;

    let policy = UpdatePolicy::new(
        host_policy.current_version.clone(),
        host_policy.platform.clone(),
        channel,
    );
    let status = match enforce_update_policy(&signed.manifest, &policy) {
        Ok(()) => GuiUpdateCheckStatus::UpdateAvailable,
        Err(UpdateError::SameVersionRejected { .. }) => GuiUpdateCheckStatus::UpToDate,
        Err(err) => return Err(GuiError::Update(err)),
    };

    Ok(GuiUpdateCheckResponse {
        status,
        current_version: host_policy.current_version.to_string(),
        target_version: signed.manifest.version.to_string(),
        key_id: signed.signature.key_id,
        artifact_url: signed.manifest.asset_url,
        artifact_sha256: signed.manifest.sha256,
    })
}

async fn run_dry_run_download(
    host_policy: &GuiUpdaterPolicy,
    signed: &SignedReleaseManifest,
    connect_timeout: Duration,
    timeout: Duration,
) -> Result<GuiUpdateApplyResponse, GuiError> {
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
    let mut config = DownloadConfig::new(staging_tempdir.path(), DEFAULT_GUI_MAX_ARTIFACT_BYTES)
        .with_loopback_http_for_tests(host_policy.allow_insecure_loopback_http);
    config.connect_timeout = connect_timeout;
    config.request_timeout = timeout;

    let staged_res = download_verified_artifact(&signed.manifest, &config).await;
    let verified_sha256 = match staged_res {
        Ok(staged) => {
            let sha = staged.sha256().to_owned();
            let _ = tokio::task::spawn_blocking(move || {
                drop(staged);
                drop(staging_tempdir);
            })
            .await;
            sha
        }
        Err(err) => {
            let _ = tokio::task::spawn_blocking(move || drop(staging_tempdir)).await;
            return Err(GuiError::Update(err));
        }
    };

    Ok(GuiUpdateApplyResponse {
        status: GuiUpdateApplyStatus::DryRun,
        current_version: host_policy.current_version.to_string(),
        target_version: signed.manifest.version.to_string(),
        key_id: signed.signature.key_id.clone(),
        artifact_url: signed.manifest.asset_url.clone(),
        artifact_sha256: verified_sha256,
        dry_run: true,
        backup_cleaned: false,
    })
}

/// Vérifie, télécharge en flux borné sans redirection et applique atomiquement une mise à jour
/// signée via `unleash-update` selon la [`GuiUpdaterPolicy`] épinglée côté hôte (ou s'arrête
/// avant écriture si `dry_run == true`).
///
/// # Errors
/// Retourne [`GuiError::InvalidInput`] ou [`GuiError::Update`] sans modifier la cible avant
/// validation cryptographique et d'empreinte complète.
///
/// # Cancellation safety
/// Annuler le `Future` avant l'échange atomique supprime le fichier de staging temporaire et laisse
/// la cible hôte intacte.
pub async fn apply_release_update(
    host_policy: &GuiUpdaterPolicy,
    request: &GuiUpdateApplyRequest,
) -> Result<GuiUpdateApplyResponse, GuiError> {
    let channel = parse_channel(request.channel.as_deref())?;
    let expected_version =
        parse_expected_target_version(request.expected_target_version.as_deref())?;

    let target_for_check = host_policy.target_bin.clone();
    let inspection = tokio::task::spawn_blocking(move || inspect_target_bin(&target_for_check))
        .await
        .map_err(|err| {
            GuiError::Update(UpdateError::Transport(format!(
                "tâche de validation cible interrompue : {err}"
            )))
        })??;

    let signed = fetch_signed_manifest(host_policy).await?;
    let policy = UpdatePolicy::new(
        host_policy.current_version.clone(),
        host_policy.platform.clone(),
        channel,
    );
    verify_signed_manifest_for_policy(&signed, &host_policy.trusted_keys, &policy)?;

    if let Some(expected) = expected_version
        && signed.manifest.version != expected
    {
        return Err(GuiError::InvalidInput {
            detail: format!(
                "version cible inattendue : attendu {expected}, reçu {}",
                signed.manifest.version
            ),
        });
    }

    let timeout = host_policy
        .timeout
        .clamp(Duration::from_millis(100), Duration::from_secs(300));
    let connect_timeout = timeout
        .min(Duration::from_secs(5))
        .max(Duration::from_millis(100));

    if request.dry_run {
        return run_dry_run_download(host_policy, &signed, connect_timeout, timeout).await;
    }

    let mut config = DownloadConfig::new(inspection.parent, DEFAULT_GUI_MAX_ARTIFACT_BYTES)
        .with_loopback_http_for_tests(host_policy.allow_insecure_loopback_http);
    config.connect_timeout = connect_timeout;
    config.request_timeout = timeout;

    let require_exec = inspection.was_executable;
    let receipt = execute_signed_update(
        &signed,
        &host_policy.trusted_keys,
        &policy,
        &config,
        &host_policy.target_bin,
        move |installed_path| verify_installed_binary_post_swap(installed_path, require_exec),
    )
    .await?;

    Ok(GuiUpdateApplyResponse {
        status: GuiUpdateApplyStatus::Applied,
        current_version: host_policy.current_version.to_string(),
        target_version: signed.manifest.version.to_string(),
        key_id: signed.signature.key_id,
        artifact_url: signed.manifest.asset_url,
        artifact_sha256: receipt.installed_sha256,
        dry_run: false,
        backup_cleaned: receipt.backup_cleaned,
    })
}

/// Commande Tauri `gui_check_update` : vérifie un manifeste signé selon la politique épinglée
/// dans [`GuiAppState`] (échoue *fail-closed* si aucune politique hôte n'est configurée).
///
/// # Errors
/// Retourne [`GuiError::UpdaterNotConfigured`] ou propage [`check_release_update`].
#[tauri::command]
pub async fn gui_check_update(
    state: tauri::State<'_, GuiAppState>,
    input: GuiUpdateCheckRequest,
) -> Result<GuiUpdateCheckResponse, GuiError> {
    let policy = state
        .updater_policy()
        .ok_or(GuiError::UpdaterNotConfigured)?;
    check_release_update(policy, &input).await
}

/// Commande Tauri `gui_apply_update` : vérifie, télécharge et applique une mise à jour signée
/// selon la politique épinglée dans [`GuiAppState`] (échoue *fail-closed* sans politique hôte).
///
/// # Errors
/// Retourne [`GuiError::UpdaterNotConfigured`] ou propage [`apply_release_update`].
#[tauri::command]
pub async fn gui_apply_update(
    state: tauri::State<'_, GuiAppState>,
    input: GuiUpdateApplyRequest,
) -> Result<GuiUpdateApplyResponse, GuiError> {
    let policy = state
        .updater_policy()
        .ok_or(GuiError::UpdaterNotConfigured)?;
    apply_release_update(policy, &input).await
}
