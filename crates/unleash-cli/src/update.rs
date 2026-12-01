// SPDX-License-Identifier: Apache-2.0
//! Commandes CLI `unleash update check` et `unleash update apply` (`ADR-14`, `Q-16`, `EXT-DIST`).
//!
//! Délègue intégralement la vérification Ed25519 sur JSON canonique RFC 8785, la politique
//! `SemVer` anti-downgrade et de canal, le téléchargement borné sans redirection avec contrôle
//! SHA-256 en streaming et l'échange atomique avec retour arrière à la crate `unleash-update`.
//! Hors protocole daemon : aucun socket IPC n'est ouvert.
//!
//! Note : la factorisation du téléchargement de manifeste dans `unleash-update` (`S1`/`M6`) est
//! volontairement différée hors périmètre Wave 4C pour rester strictement disjoint de
//! `crates/unleash-update/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use unleash_update::{
    DownloadConfig, ReleaseChannel, SignedReleaseManifest, TrustedPublicKey, UpdateError,
    UpdatePolicy, download_verified_artifact, enforce_update_policy, execute_signed_update,
    inspect_orphan_rollbacks, validate_asset_url, verify_signed_manifest,
    verify_signed_manifest_for_policy,
};

use crate::CliError;

/// Taille maximale autorisée pour le document JSON d'un manifeste de release signé (256 Kio).
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

/// Plafond maximal de téléchargement d'un artefact de release (256 Mio).
pub const DEFAULT_MAX_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;

/// Canal de distribution sélectionnable en ligne de commande.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReleaseChannelArg {
    /// Canal stable (aucune pré-release acceptée).
    Stable,
    /// Canal bêta.
    Beta,
}

impl From<ReleaseChannelArg> for ReleaseChannel {
    fn from(value: ReleaseChannelArg) -> Self {
        match value {
            ReleaseChannelArg::Stable => Self::Stable,
            ReleaseChannelArg::Beta => Self::Beta,
        }
    }
}

/// Sous-commandes `unleash update`.
#[derive(Debug, Subcommand)]
pub enum UpdateCommand {
    /// Vérifie la signature Ed25519 et la disponibilité d'une mise à jour sans rien modifier.
    Check(UpdateCheckArgs),
    /// Vérifie, télécharge en flux borné et applique atomiquement une mise à jour signée.
    Apply(UpdateApplyArgs),
}

/// Arguments de `unleash update check`.
#[derive(Debug, Clone, Args)]
pub struct UpdateCheckArgs {
    /// URL HTTPS du manifeste signé (`http://127.0.0.1:<port>/...` uniquement avec `--allow-insecure-loopback-http`).
    #[arg(long)]
    pub manifest_url: String,

    /// Clé publique Ed25519 de confiance encodée en hexadécimal (64 caractères).
    #[arg(long)]
    pub public_key_hex: String,

    /// Identifiant de clé attendu (`signature.key_id`), optionnel.
    #[arg(long)]
    pub key_id: Option<String>,

    /// Canal autorisé (`stable` ou `beta`).
    #[arg(long, value_enum, default_value_t = ReleaseChannelArg::Stable)]
    pub channel: ReleaseChannelArg,

    /// Version `SemVer` courante à comparer (défaut : version compilée du binaire `unleash`).
    #[arg(long)]
    pub current_version: Option<String>,

    /// Triple plateforme cible (défaut : plateforme courante).
    #[arg(long)]
    pub platform: Option<String>,

    /// Autorise explicitement `http://` sur loopback uniquement (tests locaux ; faux par défaut).
    #[arg(long)]
    pub allow_insecure_loopback_http: bool,
}

/// Arguments de `unleash update apply`.
#[derive(Debug, Clone, Args)]
pub struct UpdateApplyArgs {
    /// URL HTTPS du manifeste signé (`http://127.0.0.1:<port>/...` uniquement avec `--allow-insecure-loopback-http`).
    #[arg(long)]
    pub manifest_url: String,

    /// Clé publique Ed25519 de confiance encodée en hexadécimal (64 caractères).
    #[arg(long)]
    pub public_key_hex: String,

    /// Chemin du binaire cible à remplacer atomiquement.
    #[arg(long)]
    pub target_bin: PathBuf,

    /// Identifiant de clé attendu (`signature.key_id`), optionnel.
    #[arg(long)]
    pub key_id: Option<String>,

    /// Canal autorisé (`stable` ou `beta`).
    #[arg(long, value_enum, default_value_t = ReleaseChannelArg::Stable)]
    pub channel: ReleaseChannelArg,

    /// Version `SemVer` courante à comparer (défaut : version compilée du binaire `unleash`).
    #[arg(long)]
    pub current_version: Option<String>,

    /// Vérifie signature, politique, téléchargement et SHA-256 sans modifier `--target-bin`.
    #[arg(long)]
    pub dry_run: bool,

    /// Triple plateforme cible (défaut : plateforme courante).
    #[arg(long)]
    pub platform: Option<String>,

    /// Autorise explicitement `http://` sur loopback uniquement (tests locaux ; faux par défaut).
    #[arg(long)]
    pub allow_insecure_loopback_http: bool,

    /// Argument optionnel passé au binaire installé après échange atomique (ex. `--version`) ;
    /// tout échec déclenche un retour arrière atomique automatique.
    #[arg(long, allow_hyphen_values = true)]
    pub verify_exec_arg: Option<String>,
}

/// Statut retourné par `unleash update check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateCheckStatus {
    /// La version installée correspond déjà à la version signée du manifeste.
    UpToDate,
    /// Une version strictement supérieure et signée est disponible pour cette plateforme.
    UpdateAvailable,
}

/// Rapport JSON structuré émis par `unleash update check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateCheckReport {
    /// Disponibilité observée (`up_to_date` ou `update_available`).
    pub status: UpdateCheckStatus,
    /// Version `SemVer` actuellement installée.
    pub current_version: String,
    /// Version `SemVer` signée dans le manifeste.
    pub target_version: String,
    /// Identifiant de clé Ed25519 vérifié.
    pub key_id: String,
    /// URL de l'artefact vérifié.
    pub artifact_url: String,
    /// Empreinte SHA-256 hexadécimale attendue de l'artefact.
    pub artifact_sha256: String,
}

/// Statut retourné par `unleash update apply`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateApplyStatus {
    /// Remplacement atomique effectué et vérifié.
    Applied,
    /// Vérification et téléchargement validés sans mutation de `--target-bin`.
    DryRun,
}

/// Rapport JSON structuré émis par `unleash update apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateApplyReport {
    /// Statut d'exécution (`applied` ou `dry_run`).
    pub status: UpdateApplyStatus,
    /// Version `SemVer` précédemment installée.
    pub current_version: String,
    /// Version `SemVer` cible vérifiée ou appliquée.
    pub target_version: String,
    /// Identifiant de clé Ed25519 vérifié.
    pub key_id: String,
    /// URL de l'artefact téléchargé.
    pub artifact_url: String,
    /// Empreinte SHA-256 vérifiée de l'artefact.
    pub artifact_sha256: String,
    /// Chemin du binaire cible.
    pub target_bin: String,
    /// Indique si l'exécution était en mode simulation (`--dry-run`).
    pub dry_run: bool,
    /// Indique si la sauvegarde temporaire de rollback a été nettoyée après confirmation.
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

/// Décode et valide une clé publique Ed25519 hexadécimale (exactement 64 chiffres hex).
///
/// # Errors
/// Retourne [`CliError::InvalidArgument`] si la chaîne n'encode pas exactement 32 octets hex.
pub fn parse_public_key_hex(raw: &str) -> Result<[u8; 32], CliError> {
    if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CliError::InvalidArgument(String::from(
            "--public-key-hex doit contenir exactement 64 chiffres hexadécimaux (32 octets Ed25519)",
        )));
    }
    let decoded = hex::decode(raw)
        .map_err(|err| CliError::InvalidArgument(format!("--public-key-hex invalide : {err}")))?;
    decoded.try_into().map_err(|_| {
        CliError::InvalidArgument(String::from(
            "--public-key-hex doit décoder exactement 32 octets",
        ))
    })
}

fn validate_manifest_url_arg(
    raw: &str,
    allow_insecure_loopback_http: bool,
) -> Result<reqwest::Url, CliError> {
    if raw.trim().is_empty() {
        return Err(CliError::InvalidArgument(String::from(
            "--manifest-url ne doit pas être vide",
        )));
    }
    validate_asset_url(raw, allow_insecure_loopback_http).map_err(|err| {
        CliError::InvalidArgument(format!("--manifest-url invalide ou refusé : {err}"))
    })
}

fn parse_current_version(raw: Option<&str>) -> Result<semver::Version, CliError> {
    let source = raw.unwrap_or(env!("CARGO_PKG_VERSION"));
    semver::Version::parse(source).map_err(|err| {
        CliError::InvalidArgument(format!(
            "--current-version '{source}' n'est pas une version SemVer valide : {err}"
        ))
    })
}

fn resolve_platform(explicit: Option<&str>) -> Result<String, CliError> {
    match explicit {
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() || trimmed != value {
                return Err(CliError::InvalidArgument(String::from(
                    "--platform ne doit pas être vide ni entouré d'espaces",
                )));
            }
            Ok(trimmed.to_owned())
        }
        None => Ok(current_platform_triple()),
    }
}

fn build_trusted_key(
    explicit_key_id: Option<&str>,
    signed: &SignedReleaseManifest,
    pub_bytes: [u8; 32],
) -> Result<TrustedPublicKey, CliError> {
    let key_id = explicit_key_id.unwrap_or(&signed.signature.key_id);
    TrustedPublicKey::from_bytes(key_id, pub_bytes).map_err(CliError::Update)
}

async fn fetch_signed_manifest(
    parsed_url: reqwest::Url,
    timeout: Duration,
) -> Result<SignedReleaseManifest, CliError> {
    let https_only = parsed_url.scheme() == "https";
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
        .map_err(|err| CliError::Update(UpdateError::Transport(err.to_string())))?;

    let mut response = client
        .get(parsed_url)
        .send()
        .await
        .map_err(|err| CliError::Update(UpdateError::Transport(err.to_string())))?;

    if !response.status().is_success() {
        return Err(CliError::Update(UpdateError::HttpStatus {
            status: response.status().as_u16(),
        }));
    }

    if let Some(content_length) = response.content_length()
        && content_length > MAX_MANIFEST_BYTES
    {
        return Err(CliError::Update(UpdateError::DownloadTooLarge {
            observed_bytes: content_length,
            max_bytes: MAX_MANIFEST_BYTES,
        }));
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| CliError::Update(UpdateError::Transport(err.to_string())))?
    {
        let next_len = body.len().checked_add(chunk.len()).ok_or(CliError::Update(
            UpdateError::DownloadTooLarge {
                observed_bytes: u64::MAX,
                max_bytes: MAX_MANIFEST_BYTES,
            },
        ))?;
        let next_len_u64 = u64::try_from(next_len).unwrap_or(u64::MAX);
        if next_len_u64 > MAX_MANIFEST_BYTES {
            return Err(CliError::Update(UpdateError::DownloadTooLarge {
                observed_bytes: next_len_u64,
                max_bytes: MAX_MANIFEST_BYTES,
            }));
        }
        body.extend_from_slice(&chunk);
    }

    let raw = std::str::from_utf8(&body).map_err(|err| {
        CliError::Update(UpdateError::InvalidManifest(format!(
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
                "le chemin --target-bin doit contenir un répertoire parent explicite",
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
    verify_exec_arg: Option<&str>,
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

    if let Some(arg) = verify_exec_arg {
        let status = Command::new(installed_path)
            .arg(arg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|err| format!("échec exécution post-échange ({arg}) : {err}"))?;
        if !status.success() {
            return Err(format!(
                "le contrôle post-échange ({arg}) a échoué avec le statut {status}"
            ));
        }
    }
    Ok(())
}

/// Exécute `unleash update check` et retourne le rapport structuré [`UpdateCheckReport`].
///
/// # Errors
/// Retourne [`CliError::InvalidArgument`] si un paramètre CLI est mal formé, ou
/// [`CliError::Update`] en cas d'échec réseau, signature invalide, downgrade ou canal incompatible.
///
/// # Cancellation safety
/// Opération de lecture pure sans aucune écriture disque.
pub async fn run_update_check(
    args: &UpdateCheckArgs,
    timeout: Duration,
) -> Result<UpdateCheckReport, CliError> {
    let parsed_manifest_url =
        validate_manifest_url_arg(&args.manifest_url, args.allow_insecure_loopback_http)?;
    let pub_bytes = parse_public_key_hex(&args.public_key_hex)?;
    let current_version = parse_current_version(args.current_version.as_deref())?;
    let platform = resolve_platform(args.platform.as_deref())?;
    let signed = fetch_signed_manifest(parsed_manifest_url, timeout).await?;
    let trusted_key = build_trusted_key(args.key_id.as_deref(), &signed, pub_bytes)?;

    verify_signed_manifest(&signed, &[trusted_key])?;
    let _ = validate_asset_url(
        &signed.manifest.asset_url,
        args.allow_insecure_loopback_http,
    )?;

    let policy = UpdatePolicy::new(current_version.clone(), platform, args.channel.into());
    let status = match enforce_update_policy(&signed.manifest, &policy) {
        Ok(()) => UpdateCheckStatus::UpdateAvailable,
        Err(UpdateError::SameVersionRejected { .. }) => UpdateCheckStatus::UpToDate,
        Err(err) => return Err(CliError::Update(err)),
    };

    Ok(UpdateCheckReport {
        status,
        current_version: current_version.to_string(),
        target_version: signed.manifest.version.to_string(),
        key_id: signed.signature.key_id,
        artifact_url: signed.manifest.asset_url,
        artifact_sha256: signed.manifest.sha256,
    })
}

/// Exécute `unleash update apply` (ou `--dry-run`) et retourne le rapport [`UpdateApplyReport`].
///
/// # Errors
/// Retourne [`CliError::InvalidArgument`] ou [`CliError::Update`] sans jamais muter `--target-bin`
/// avant validation complète Ed25519, politique `SemVer` et SHA-256 en streaming.
///
/// # Cancellation safety
/// Annuler le `Future` avant l'échange atomique supprime le fichier de staging temporaire et laisse
/// `--target-bin` inchangé.
pub async fn run_update_apply(
    args: &UpdateApplyArgs,
    timeout: Duration,
) -> Result<UpdateApplyReport, CliError> {
    let parsed_manifest_url =
        validate_manifest_url_arg(&args.manifest_url, args.allow_insecure_loopback_http)?;
    let pub_bytes = parse_public_key_hex(&args.public_key_hex)?;
    let current_version = parse_current_version(args.current_version.as_deref())?;
    let platform = resolve_platform(args.platform.as_deref())?;

    let target_for_check = args.target_bin.clone();
    let inspection = tokio::task::spawn_blocking(move || inspect_target_bin(&target_for_check))
        .await
        .map_err(|err| {
            CliError::Update(UpdateError::Transport(format!(
                "tâche de validation cible interrompue : {err}"
            )))
        })??;

    let signed = fetch_signed_manifest(parsed_manifest_url, timeout).await?;
    let trusted_key = build_trusted_key(args.key_id.as_deref(), &signed, pub_bytes)?;
    let policy = UpdatePolicy::new(current_version.clone(), platform, args.channel.into());

    verify_signed_manifest_for_policy(&signed, std::slice::from_ref(&trusted_key), &policy)?;

    let connect_timeout = timeout
        .min(Duration::from_secs(5))
        .max(Duration::from_millis(100));

    if args.dry_run {
        let staging_tempdir = tokio::task::spawn_blocking(tempfile::tempdir)
            .await
            .map_err(|err| {
                CliError::Update(UpdateError::Transport(format!(
                    "tâche de staging dry-run interrompue : {err}"
                )))
            })?
            .map_err(|source| {
                CliError::Update(UpdateError::Io {
                    operation: "create_dry_run_staging_dir",
                    source,
                })
            })?;
        let mut config = DownloadConfig::new(staging_tempdir.path(), DEFAULT_MAX_ARTIFACT_BYTES)
            .with_loopback_http_for_tests(args.allow_insecure_loopback_http);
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
                return Err(CliError::Update(err));
            }
        };

        return Ok(UpdateApplyReport {
            status: UpdateApplyStatus::DryRun,
            current_version: current_version.to_string(),
            target_version: signed.manifest.version.to_string(),
            key_id: signed.signature.key_id,
            artifact_url: signed.manifest.asset_url,
            artifact_sha256: verified_sha256,
            target_bin: args.target_bin.display().to_string(),
            dry_run: true,
            backup_cleaned: false,
        });
    }

    let mut config = DownloadConfig::new(inspection.parent, DEFAULT_MAX_ARTIFACT_BYTES)
        .with_loopback_http_for_tests(args.allow_insecure_loopback_http);
    config.connect_timeout = connect_timeout;
    config.request_timeout = timeout;

    let require_exec = inspection.was_executable;
    let verify_arg = args.verify_exec_arg.clone();
    let receipt = execute_signed_update(
        &signed,
        &[trusted_key],
        &policy,
        &config,
        &args.target_bin,
        move |installed_path| {
            verify_installed_binary_post_swap(installed_path, require_exec, verify_arg.as_deref())
        },
    )
    .await?;

    Ok(UpdateApplyReport {
        status: UpdateApplyStatus::Applied,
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

/// Point d'entrée de `Commands::Update` appelé depuis [`crate::run_cli`].
///
/// # Errors
/// Retourne [`CliError`] selon la matrice de codes de sortie `F015`.
pub async fn run_update_command(
    action: &UpdateCommand,
    timeout: Duration,
) -> Result<Value, CliError> {
    match action {
        UpdateCommand::Check(args) => {
            let report = run_update_check(args, timeout).await?;
            Ok(serde_json::to_value(report)?)
        }
        UpdateCommand::Apply(args) => {
            let report = run_update_apply(args, timeout).await?;
            Ok(serde_json::to_value(report)?)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_public_key_hex_accepts_64_hex_and_rejects_malformed() {
        let valid = "ab".repeat(32);
        let decoded = parse_public_key_hex(&valid).unwrap();
        assert_eq!(decoded, [0xab_u8; 32]);

        assert!(parse_public_key_hex("deadbeef").is_err());
        assert!(parse_public_key_hex(&"zz".repeat(32)).is_err());
        assert!(parse_public_key_hex(&format!(" {} ", "ab".repeat(32))).is_err());
    }

    #[test]
    fn validate_manifest_url_arg_enforces_https_and_explicit_loopback_opt_in() {
        assert!(validate_manifest_url_arg("", false).is_err());
        assert!(validate_manifest_url_arg("not-a-url", false).is_err());
        assert!(validate_manifest_url_arg("http://127.0.0.1:8080/m.json", false).is_err());
        assert!(validate_manifest_url_arg("http://127.0.0.1:8080/m.json", true).is_ok());
        assert!(validate_manifest_url_arg("http://example.com/m.json", true).is_err());
        assert!(validate_manifest_url_arg("https://releases.ovpt.example/m.json", false).is_ok());
    }

    #[test]
    fn current_platform_triple_is_non_empty() {
        let triple = current_platform_triple();
        assert!(!triple.is_empty());
        assert!(triple.contains('-'));
    }
}
