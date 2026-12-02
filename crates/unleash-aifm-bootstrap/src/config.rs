// SPDX-License-Identifier: Apache-2.0
//! Configuration locale stricte du bootstrap worker AIFM (`ADR-24`).
//!
//! Sépare rigoureusement la configuration de confiance et réseau de l'installation des
//! coordonnées de la mission et du daemon local. Refuse tout chemin `.claude/` (`INV-046`),
//! toute origine hors liste blanche, toute URL non `HTTPS` ou porteuse d'identifiants/query/fragment,
//! et ne divulgue jamais le jeton porteur ni la clé privée client dans `Debug` (`INV-052`).

use std::collections::BTreeSet;
use std::fmt;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use unleash_domain::Sha256Digest;
use unleash_platform::{
    PlatformError, assert_not_under_claude, qualify_local_filesystem, redact_url_for_audit,
    validate_rendezvous_dir,
};
use unleash_protocol::from_json_str_strict;
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::error::BootstrapError;
use crate::wire::{parse_canonical_uuid, parse_prefixed_sha256, validate_git_revision_40};

/// Seuil minimal par défaut d'espace disque libre exigé sur `data_root` (`1 GiB`).
pub const DEFAULT_MIN_FREE_BYTES: u64 = 1_073_741_824;

/// Version de schéma optionnelle de la configuration JSON locale de bootstrap.
pub const SCHEMA_BOOTSTRAP_CONFIG_V1: &str = "unleash.aifm-bootstrap-config.v1";

/// Plafond de lecture pour le fichier JSON de configuration (`64 KiB`).
const MAX_CONFIG_FILE_BYTES: usize = 64 * 1024;

/// Plafond de lecture pour les fichiers PEM (`1 MiB`).
const MAX_PEM_FILE_BYTES: usize = 1024 * 1024;

/// Plafond exact côté AIFM pour le jeton Bearer (`worker_http.py` : `1..=8192`).
const MAX_BEARER_TOKEN_BYTES: usize = 8_192;

/// Configuration JSON brute d'amorçage worker opt-in fournie à `unleash worker bootstrap --aifm-config`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AifmBootstrapConfig {
    /// Version de schéma optionnelle (`"unleash.aifm-bootstrap-config.v1"` si présente).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<String>,
    /// Origine HTTPS exacte du service AIFM C12 (`https://hote[:port]`).
    pub base_url: String,
    /// Chemin du certificat CA racine du serveur AIFM (épinglage exclusif, sans racines système).
    pub server_ca_pem_path: PathBuf,
    /// Chemin du certificat client mTLS (liant l'instance/Pod).
    pub client_cert_pem_path: PathBuf,
    /// Chemin de la clé privée client mTLS.
    pub client_key_pem_path: PathBuf,
    /// Chemin optionnel du jeton court d'audience AIFM lu dans `Zeroizing<String>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token_path: Option<PathBuf>,
    /// Liste blanche explicite d'origines HTTPS autorisées par le profil réseau du worker.
    pub allowed_bootstrap_origins: Vec<String>,
    /// Identifiant UUID de l'installation AI-Guard attendue.
    #[serde(
        deserialize_with = "deserialize_uuid_strict",
        serialize_with = "serialize_uuid_canonical"
    )]
    pub expected_installation_id: Uuid,
    /// Empreinte SHA-256 attendue de la politique AI-Guard (`sha256:<64hex>`).
    pub expected_policy_digest: String,
    /// Empreinte SHA-256 attendue de l'image distribuable (`sha256:<64hex>`).
    pub expected_image_digest: String,
    /// SHA Git complet (40 hex minuscules) ; par défaut issu de `UNLEASH_GIT_REVISION` s'il est configuré.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unleash_revision: Option<String>,
    /// Identifiant UUID de la mission attribuée.
    #[serde(
        deserialize_with = "deserialize_uuid_strict",
        serialize_with = "serialize_uuid_canonical"
    )]
    pub mission_id: Uuid,
    /// Identifiant UUID de la tentative attribuée.
    #[serde(
        deserialize_with = "deserialize_uuid_strict",
        serialize_with = "serialize_uuid_canonical"
    )]
    pub attempt_id: Uuid,
    /// Répertoire de rendez-vous privé (`0700`) où `unleashd` expose `daemon.sock` et `admin-proof`.
    pub rendezvous_dir: PathBuf,
    /// Racine de données locale et inscriptible de `unleashd` (`>= 1 GiB` libre par défaut).
    pub data_root: PathBuf,
    /// Chemin optionnel du fichier d'état `0600` mémorisant `acknowledgement_id` avant `/acknowledge`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_file_path: Option<PathBuf>,
    /// Plancher optionnel d'espace libre en octets (par défaut [`DEFAULT_MIN_FREE_BYTES`] = `1 GiB`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_free_bytes: Option<u64>,
}

impl fmt::Debug for AifmBootstrapConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AifmBootstrapConfig")
            .field("schema_version", &self.schema_version)
            .field("base_url", &redact_url_for_audit(&self.base_url))
            .field("server_ca_pem_path", &self.server_ca_pem_path)
            .field("client_cert_pem_path", &self.client_cert_pem_path)
            .field("client_key_pem_path", &"<REDACTED_PATH>")
            .field(
                "bearer_token_path",
                &self.bearer_token_path.as_ref().map(|_| "<REDACTED_PATH>"),
            )
            .field("allowed_bootstrap_origins", &self.allowed_bootstrap_origins)
            .field("expected_installation_id", &self.expected_installation_id)
            .field("expected_policy_digest", &self.expected_policy_digest)
            .field("expected_image_digest", &self.expected_image_digest)
            .field("unleash_revision", &self.unleash_revision)
            .field("mission_id", &self.mission_id)
            .field("attempt_id", &self.attempt_id)
            .field("rendezvous_dir", &self.rendezvous_dir)
            .field("data_root", &self.data_root)
            .field("state_file_path", &self.state_file_path)
            .field("min_free_bytes", &self.min_free_bytes)
            .finish()
    }
}

/// Configuration de confiance et réseau de l'installation (jamais altérable par AIFM).
#[derive(Clone, PartialEq, Eq)]
pub struct InstallationTrustConfig {
    /// Origine HTTPS normalisée du service AIFM C12.
    pub base_origin: String,
    /// Liste blanche normalisée d'origines autorisées contenant `base_origin`.
    pub allowed_bootstrap_origins: BTreeSet<String>,
    /// Chemin du certificat CA racine du serveur AIFM.
    pub server_ca_pem_path: PathBuf,
    /// Chemin du certificat client mTLS.
    pub client_cert_pem_path: PathBuf,
    /// Chemin de la clé privée client mTLS.
    pub client_key_pem_path: PathBuf,
    /// Chemin optionnel du jeton porteur.
    pub bearer_token_path: Option<PathBuf>,
    /// Identifiant d'installation attendu.
    pub expected_installation_id: Uuid,
    /// Digest attendu de politique AI-Guard.
    pub expected_policy_digest: Sha256Digest,
    /// Digest attendu d'image container.
    pub expected_image_digest: Sha256Digest,
    /// SHA Git complet (40 hex minuscules) de cette build Unleash.
    pub unleash_revision: String,
}

impl fmt::Debug for InstallationTrustConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstallationTrustConfig")
            .field("base_origin", &self.base_origin)
            .field("allowed_bootstrap_origins", &self.allowed_bootstrap_origins)
            .field("server_ca_pem_path", &self.server_ca_pem_path)
            .field("client_cert_pem_path", &self.client_cert_pem_path)
            .field("client_key_pem_path", &"<REDACTED_PATH>")
            .field(
                "bearer_token_path",
                &self.bearer_token_path.as_ref().map(|_| "<REDACTED_PATH>"),
            )
            .field("expected_installation_id", &self.expected_installation_id)
            .field("expected_policy_digest", &self.expected_policy_digest)
            .field("expected_image_digest", &self.expected_image_digest)
            .field("unleash_revision", &self.unleash_revision)
            .finish()
    }
}

/// Coordonnées de mission attribuée demandées par le worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissionCoordinates {
    /// Identifiant UUID de la mission.
    pub mission_id: Uuid,
    /// Identifiant UUID de la tentative.
    pub attempt_id: Uuid,
}

/// Coordonnées locales du daemon `unleashd` cible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonBootstrapCoordinates {
    /// Répertoire de rendez-vous privé `0700`.
    pub rendezvous_dir: PathBuf,
    /// Racine de données locale qualifiée et inscriptible.
    pub data_root: PathBuf,
    /// Chemin optionnel du fichier de reprise `0600`.
    pub state_file_path: Option<PathBuf>,
    /// Espace disque libre minimum exigé sur `data_root`.
    pub min_free_bytes: u64,
}

/// Matériel cryptographique chargé en mémoire et protégé par zéroïsation (`Zeroizing`).
pub struct LoadedTrustMaterial {
    /// Certificat(s) CA serveur au format PEM.
    pub server_ca_pem: Vec<u8>,
    /// Chaîne certificat + clé privée client combinée au format PEM dans `Zeroizing`.
    pub client_identity_pem: Zeroizing<Vec<u8>>,
    /// Jeton porteur optionnel dans `Zeroizing<String>`.
    pub bearer_token: Option<Zeroizing<String>>,
}

impl fmt::Debug for LoadedTrustMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedTrustMaterial")
            .field("server_ca_pem_len", &self.server_ca_pem.len())
            .field("client_identity_pem", &"<REDACTED>")
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<REDACTED>"),
            )
            .finish()
    }
}

/// Configuration validée et scindée entre confiance d'installation, mission et daemon local.
#[derive(Debug, Clone)]
pub struct ValidatedAifmBootstrapConfig {
    /// Paramètres de confiance et réseau d'installation.
    pub trust: InstallationTrustConfig,
    /// Identifiants de mission et tentative.
    pub mission: MissionCoordinates,
    /// Coordonnées locales du daemon cible.
    pub daemon: DaemonBootstrapCoordinates,
}

impl AifmBootstrapConfig {
    /// Lit et valide strictement une configuration JSON depuis `path` sans aucune clé dupliquée.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si le chemin touche `.claude/`, si le fichier dépasse `64 KiB`,
    /// contient une clé dupliquée/inconnue, ou viole les règles de confiance/stockage.
    pub fn load_from_path(path: &Path) -> Result<Self, BootstrapError> {
        check_not_claude_path(path)?;
        let raw = read_bounded_utf8_file(path, MAX_CONFIG_FILE_BYTES, "read_bootstrap_config")?;
        from_json_str_strict(&raw).map_err(|err| BootstrapError::ConfigValidation {
            reason: format!("configuration JSON bootstrap invalide : {err}"),
        })
    }

    /// Valide l'ensemble des contraintes statiques et locales (origines HTTPS, `.claude/`,
    /// digests, révision Unleash, écriture et espace libre de `data_root`, matériel mTLS).
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] dès la première violation de sécurité ou précondition locale.
    pub fn validate_and_load(
        &self,
    ) -> Result<(ValidatedAifmBootstrapConfig, LoadedTrustMaterial), BootstrapError> {
        let trust = self.validate_trust_config()?;
        let min_free_bytes = self.validate_local_coordinates()?;
        let material = self.load_trust_material()?;

        let validated = ValidatedAifmBootstrapConfig {
            trust,
            mission: MissionCoordinates {
                mission_id: self.mission_id,
                attempt_id: self.attempt_id,
            },
            daemon: DaemonBootstrapCoordinates {
                rendezvous_dir: self.rendezvous_dir.clone(),
                data_root: self.data_root.clone(),
                state_file_path: self.state_file_path.clone(),
                min_free_bytes,
            },
        };
        Ok((validated, material))
    }

    fn validate_trust_config(&self) -> Result<InstallationTrustConfig, BootstrapError> {
        if let Some(ref version) = self.schema_version
            && version != SCHEMA_BOOTSTRAP_CONFIG_V1
        {
            return Err(BootstrapError::ConfigValidation {
                reason: format!(
                    "schema_version '{version}' inattendu (attendu '{SCHEMA_BOOTSTRAP_CONFIG_V1}')"
                ),
            });
        }

        let base_origin = normalize_strict_https_origin(&self.base_url, "base_url")?;
        if self.allowed_bootstrap_origins.is_empty() {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "allowed_bootstrap_origins ne peut pas être vide (profil réseau requis)",
                ),
            });
        }

        let mut allowlist = BTreeSet::new();
        for entry in &self.allowed_bootstrap_origins {
            let norm = normalize_strict_https_origin(entry, "allowed_bootstrap_origins")?;
            allowlist.insert(norm);
        }
        if !allowlist.contains(&base_origin) {
            return Err(BootstrapError::ConfigValidation {
                reason: format!(
                    "base_url '{}' absente de allowed_bootstrap_origins",
                    redact_url_for_audit(&base_origin)
                ),
            });
        }

        let expected_policy_digest =
            parse_prefixed_sha256(&self.expected_policy_digest).map_err(|err| {
                BootstrapError::ConfigValidation {
                    reason: format!("expected_policy_digest invalide : {err}"),
                }
            })?;
        let expected_image_digest =
            parse_prefixed_sha256(&self.expected_image_digest).map_err(|err| {
                BootstrapError::ConfigValidation {
                    reason: format!("expected_image_digest invalide : {err}"),
                }
            })?;
        let unleash_revision =
            resolve_and_validate_unleash_revision(self.unleash_revision.as_deref())?;

        Ok(InstallationTrustConfig {
            base_origin,
            allowed_bootstrap_origins: allowlist,
            server_ca_pem_path: self.server_ca_pem_path.clone(),
            client_cert_pem_path: self.client_cert_pem_path.clone(),
            client_key_pem_path: self.client_key_pem_path.clone(),
            bearer_token_path: self.bearer_token_path.clone(),
            expected_installation_id: self.expected_installation_id,
            expected_policy_digest,
            expected_image_digest,
            unleash_revision,
        })
    }

    fn validate_local_coordinates(&self) -> Result<u64, BootstrapError> {
        for path in [
            &self.server_ca_pem_path,
            &self.client_cert_pem_path,
            &self.client_key_pem_path,
            &self.rendezvous_dir,
            &self.data_root,
        ] {
            check_not_claude_path(path)?;
        }
        if let Some(ref token_path) = self.bearer_token_path {
            check_not_claude_path(token_path)?;
        }
        if let Some(ref state_path) = self.state_file_path {
            check_not_claude_path(state_path)?;
        }

        let min_free_bytes = self.min_free_bytes.unwrap_or(DEFAULT_MIN_FREE_BYTES);
        if min_free_bytes == 0 {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from("min_free_bytes doit être strictement positif"),
            });
        }

        qualify_data_root(&self.data_root, min_free_bytes)?;
        validate_rendezvous_dir(&self.rendezvous_dir)?;
        Ok(min_free_bytes)
    }

    fn load_trust_material(&self) -> Result<LoadedTrustMaterial, BootstrapError> {
        let mut server_ca_buf = read_bounded_bytes_checked(
            &self.server_ca_pem_path,
            MAX_PEM_FILE_BYTES,
            "read_ca_pem",
            false,
        )?;
        let server_ca_pem = std::mem::take(&mut *server_ca_buf);
        let cert_pem = read_bounded_bytes_checked(
            &self.client_cert_pem_path,
            MAX_PEM_FILE_BYTES,
            "read_client_cert_pem",
            false,
        )?;
        let key_pem = read_bounded_bytes_checked(
            &self.client_key_pem_path,
            MAX_PEM_FILE_BYTES,
            "read_client_key_pem",
            true,
        )?;
        let client_identity_pem = combine_cert_and_key_pem(&cert_pem, &key_pem);

        let bearer_token = match self.bearer_token_path {
            Some(ref path) => Some(read_bearer_token_file(path)?),
            None => None,
        };

        Ok(LoadedTrustMaterial {
            server_ca_pem,
            client_identity_pem,
            bearer_token,
        })
    }
}

/// Normalise et valide une origine HTTPS stricte sans `userinfo`, chemin, query ou fragment.
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] pour toute URL non HTTPS, opaque ou contenant
/// des composants hors `https://host[:port]`.
pub fn normalize_strict_https_origin(
    raw: &str,
    field_name: &str,
) -> Result<String, BootstrapError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} ne peut pas être vide"),
        });
    }
    let redacted = redact_url_for_audit(trimmed);
    let parsed = Url::parse(trimmed).map_err(|err| BootstrapError::ConfigValidation {
        reason: format!("{field_name} invalide ({redacted}) : {err}"),
    })?;
    if parsed.scheme() != "https" {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} exige HTTPS strict ({redacted})"),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} interdit userinfo/identifiants dans l'URL ({redacted})"),
        });
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} interdit query string et fragment ({redacted})"),
        });
    }
    if parsed.path() != "/" {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} doit être une origine nue sans chemin ({redacted})"),
        });
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| BootstrapError::ConfigValidation {
            reason: format!("{field_name} sans hôte valide ({redacted})"),
        })?;
    let origin = match parsed.port() {
        Some(port) => format!("https://{host}:{port}"),
        None => format!("https://{host}"),
    };
    Ok(origin)
}

fn resolve_and_validate_unleash_revision(explicit: Option<&str>) -> Result<String, BootstrapError> {
    let candidate = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| option_env!("UNLEASH_GIT_REVISION").filter(|s| !s.is_empty()))
        .ok_or_else(|| BootstrapError::ConfigValidation {
            reason: String::from(
                "unleash_revision manquant et UNLEASH_GIT_REVISION absent à la compilation",
            ),
        })?;
    validate_git_revision_40(candidate).map_err(|err| BootstrapError::ConfigValidation {
        reason: format!("unleash_revision invalide : {err}"),
    })?;
    Ok(candidate.to_owned())
}

fn check_not_claude_path(path: &Path) -> Result<(), BootstrapError> {
    if path.as_os_str().is_empty() {
        return Err(BootstrapError::ConfigValidation {
            reason: String::from("chemin de configuration vide interdit"),
        });
    }
    assert_not_under_claude(path)?;
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        if let Ok(canon) = std::fs::canonicalize(ancestor) {
            assert_not_under_claude(&canon)?;
            break;
        }
    }
    Ok(())
}

fn qualify_data_root(data_root: &Path, min_free_bytes: u64) -> Result<(), BootstrapError> {
    let meta = std::fs::metadata(data_root).map_err(|err| BootstrapError::DataRootUnavailable {
        path: data_root.display().to_string(),
        reason: format!("répertoire inaccessible : {err}"),
    })?;
    if !meta.is_dir() {
        return Err(BootstrapError::DataRootUnavailable {
            path: data_root.display().to_string(),
            reason: String::from("n'est pas un répertoire"),
        });
    }
    qualify_local_filesystem(data_root).map_err(|err| match err {
        PlatformError::ForbiddenDocumentationPath { .. } => BootstrapError::Platform(err),
        other => BootstrapError::DataRootUnavailable {
            path: data_root.display().to_string(),
            reason: other.to_string(),
        },
    })?;

    let probe = tempfile::Builder::new()
        .prefix(".aifm-write-probe-")
        .tempfile_in(data_root)
        .map_err(|err| BootstrapError::DataRootUnavailable {
            path: data_root.display().to_string(),
            reason: format!("répertoire non inscriptible : {err}"),
        })?;
    drop(probe);

    let stat =
        rustix::fs::statvfs(data_root).map_err(|err| BootstrapError::DataRootUnavailable {
            path: data_root.display().to_string(),
            reason: format!(
                "statvfs échoué : {}",
                std::io::Error::from_raw_os_error(err.raw_os_error())
            ),
        })?;
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize
    } else {
        stat.f_bsize
    };
    let available = u128::from(stat.f_bavail).saturating_mul(u128::from(block_size));
    let available_u64 = u64::try_from(available).unwrap_or(u64::MAX);
    if available_u64 < min_free_bytes {
        return Err(BootstrapError::InsufficientStorage {
            path: data_root.display().to_string(),
            available_bytes: available_u64,
            required_bytes: min_free_bytes,
        });
    }
    Ok(())
}

fn combine_cert_and_key_pem(cert_pem: &[u8], key_pem: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut combined = Zeroizing::new(Vec::with_capacity(cert_pem.len() + key_pem.len() + 2));
    combined.extend_from_slice(cert_pem);
    if !cert_pem.ends_with(b"\n") {
        combined.push(b'\n');
    }
    combined.extend_from_slice(key_pem);
    if !key_pem.ends_with(b"\n") {
        combined.push(b'\n');
    }
    combined
}

fn open_bounded_regular_file(path: &Path, op: &'static str) -> Result<File, BootstrapError> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, open};
        let fd = open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|err| BootstrapError::Io {
            operation: op,
            path: path.display().to_string(),
            source: std::io::Error::from(err),
        })?;
        Ok(File::from(fd))
    }
    #[cfg(not(unix))]
    {
        File::open(path).map_err(|source| BootstrapError::Io {
            operation: op,
            path: path.display().to_string(),
            source,
        })
    }
}

fn read_bounded_bytes_checked(
    path: &Path,
    max_bytes: usize,
    op: &'static str,
    require_private_secret: bool,
) -> Result<Zeroizing<Vec<u8>>, BootstrapError> {
    let file = open_bounded_regular_file(path, op)?;
    let meta = file.metadata().map_err(|source| BootstrapError::Io {
        operation: op,
        path: path.display().to_string(),
        source,
    })?;
    if !meta.is_file() {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("'{}' doit être un fichier régulier", path.display()),
        });
    }
    #[cfg(unix)]
    if require_private_secret {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = meta.permissions().mode() & 0o7777;
        if (mode & 0o027) != 0 {
            return Err(BootstrapError::ConfigValidation {
                reason: format!(
                    "permissions trop larges ({mode:04o}) sur le fichier secret '{}' \
                     (écriture groupe et tout accès public interdits)",
                    path.display()
                ),
            });
        }
    }
    #[cfg(not(unix))]
    let _ = require_private_secret;

    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if meta.len() == 0 || meta.len() > max_u64 {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "fichier '{}' vide ou supérieur à {max_bytes} octets",
                path.display()
            ),
        });
    }

    let mut buf = Zeroizing::new(Vec::new());
    let limit = max_u64.saturating_add(1);
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|source| BootstrapError::Io {
            operation: op,
            path: path.display().to_string(),
            source,
        })?;
    if buf.is_empty() || buf.len() > max_bytes {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "fichier '{}' vide ou supérieur à {max_bytes} octets",
                path.display()
            ),
        });
    }
    Ok(buf)
}

fn read_bounded_utf8_file(
    path: &Path,
    max_bytes: usize,
    op: &'static str,
) -> Result<String, BootstrapError> {
    let mut bytes = read_bounded_bytes_checked(path, max_bytes, op, false)?;
    String::from_utf8(std::mem::take(&mut *bytes)).map_err(|_| BootstrapError::ConfigValidation {
        reason: format!("fichier '{}' non UTF-8", path.display()),
    })
}

fn read_bearer_token_file(path: &Path) -> Result<Zeroizing<String>, BootstrapError> {
    let raw_bytes =
        read_bounded_bytes_checked(path, MAX_BEARER_TOKEN_BYTES + 4, "read_bearer_token", true)?;
    let raw_str =
        std::str::from_utf8(&raw_bytes).map_err(|_| BootstrapError::ConfigValidation {
            reason: format!("jeton porteur dans '{}' non UTF-8", path.display()),
        })?;
    let trimmed = raw_str.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty()
        || trimmed.len() > MAX_BEARER_TOKEN_BYTES
        || trimmed.bytes().any(|b| b.is_ascii_control())
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "jeton porteur dans '{}' vide, > {MAX_BEARER_TOKEN_BYTES} octets \
                 ou contenant un caractère de contrôle ou un blanc",
                path.display()
            ),
        });
    }
    Ok(Zeroizing::new(trimmed.to_owned()))
}

fn deserialize_uuid_strict<'de, D>(deserializer: D) -> Result<Uuid, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    parse_canonical_uuid(&raw).map_err(serde::de::Error::custom)
}

fn serialize_uuid_canonical<S>(uuid: &Uuid, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&uuid.hyphenated().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use unleash_testkit::local_test_dir;

    fn write_min_files(dir: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
        let ca = dir.join("ca.crt");
        let cert = dir.join("client.crt");
        let key = dir.join("client.key");
        let tok = dir.join("secret-bearer-file.txt");
        let rdv = dir.join("rdv");
        let data = dir.join("data");
        std::fs::create_dir_all(&rdv).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&rdv, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(&ca, b"dummy-ca").unwrap();
        std::fs::write(&cert, b"dummy-cert").unwrap();
        std::fs::write(&key, b"SUPER-SECRET-PRIVATE-KEY").unwrap();
        std::fs::write(&tok, b"super-secret-bearer-token\n").unwrap();
        #[cfg(unix)]
        {
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::set_permissions(&tok, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        (ca, cert, key, tok, rdv, data)
    }

    fn sample_config(dir: &Path) -> AifmBootstrapConfig {
        let (ca, cert, key, tok, rdv, data) = write_min_files(dir);
        AifmBootstrapConfig {
            schema_version: Some(String::from(SCHEMA_BOOTSTRAP_CONFIG_V1)),
            base_url: String::from("https://127.0.0.1:8443"),
            server_ca_pem_path: ca,
            client_cert_pem_path: cert,
            client_key_pem_path: key,
            bearer_token_path: Some(tok),
            allowed_bootstrap_origins: vec![String::from("https://127.0.0.1:8443")],
            expected_installation_id: Uuid::from_u128(0x10),
            expected_policy_digest: format!("sha256:{}", "a".repeat(64)),
            expected_image_digest: format!("sha256:{}", "b".repeat(64)),
            unleash_revision: Some("c".repeat(40)),
            mission_id: Uuid::from_u128(0x20),
            attempt_id: Uuid::from_u128(0x30),
            rendezvous_dir: rdv,
            data_root: data,
            state_file_path: None,
            min_free_bytes: Some(1_024),
        }
    }

    #[test]
    fn redacted_debug_never_exposes_secrets() {
        let dir = local_test_dir("aifm-cfg-redact").unwrap();
        let mut cfg = sample_config(dir.path());
        cfg.base_url = String::from("https://user:topsecret@127.0.0.1:8443/?secret=1");
        let cfg_dbg = format!("{cfg:?}");
        assert!(!cfg_dbg.contains("topsecret"));
        assert!(!cfg_dbg.contains("secret=1"));
        assert!(!cfg_dbg.contains("client.key"));
        assert!(!cfg_dbg.contains("secret-bearer-file.txt"));
        assert!(cfg_dbg.contains("<REDACTED_PATH>"));

        let ok_cfg = sample_config(dir.path());
        let (_validated, material) = ok_cfg.validate_and_load().unwrap();
        let mat_dbg = format!("{material:?}");
        assert!(!mat_dbg.contains("SUPER-SECRET-PRIVATE-KEY"));
        assert!(!mat_dbg.contains("super-secret-bearer-token"));
        assert!(mat_dbg.contains("<REDACTED>"));
    }

    #[test]
    fn rejects_non_https_userinfo_query_allowlist_and_claude_paths() {
        let dir = local_test_dir("aifm-cfg-reject").unwrap();
        let base = sample_config(dir.path());

        let mut http_cfg = base.clone();
        http_cfg.base_url = String::from("http://127.0.0.1:8443");
        assert!(http_cfg.validate_and_load().is_err());

        let mut userinfo_cfg = base.clone();
        userinfo_cfg.base_url = String::from("https://user:pass@127.0.0.1:8443");
        assert!(userinfo_cfg.validate_and_load().is_err());

        let mut query_cfg = base.clone();
        query_cfg.base_url = String::from("https://127.0.0.1:8443?foo=bar");
        assert!(query_cfg.validate_and_load().is_err());

        let mut not_allowlisted = base.clone();
        not_allowlisted.allowed_bootstrap_origins = vec![String::from("https://other.local:8443")];
        assert!(not_allowlisted.validate_and_load().is_err());

        let mut claude_data = base.clone();
        claude_data.data_root = dir.path().join(".claude/data");
        assert!(matches!(
            claude_data.validate_and_load().unwrap_err(),
            BootstrapError::Platform(PlatformError::ForbiddenDocumentationPath { .. })
        ));

        let mut huge_space = base;
        huge_space.min_free_bytes = Some(u64::MAX);
        assert!(matches!(
            huge_space.validate_and_load().unwrap_err(),
            BootstrapError::InsufficientStorage { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_world_or_group_writable_secret_files_and_permits_0640() {
        let dir = local_test_dir("aifm-cfg-perms").unwrap();
        let cfg = sample_config(dir.path());

        // 0644 sur la clé privée -> refusé avant toute lecture.
        std::fs::set_permissions(
            &cfg.client_key_pem_path,
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(matches!(
            cfg.validate_and_load().unwrap_err(),
            BootstrapError::ConfigValidation { .. }
        ));

        // Rétablir 0640 (profil K8s fsGroup) sur la clé, mais exposer le bearer en 0644 -> refusé.
        std::fs::set_permissions(
            &cfg.client_key_pem_path,
            std::fs::Permissions::from_mode(0o640),
        )
        .unwrap();
        let bearer_path = cfg.bearer_token_path.as_ref().unwrap();
        std::fs::set_permissions(bearer_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            cfg.validate_and_load().unwrap_err(),
            BootstrapError::ConfigValidation { .. }
        ));

        // Rétablir 0440 (K8s fsGroup lecture seule) sur le bearer et 0640 sur la clé -> accepté.
        std::fs::set_permissions(bearer_path, std::fs::Permissions::from_mode(0o440)).unwrap();
        assert!(cfg.validate_and_load().is_ok());

        // 0660 (group-write) sur la clé -> refusé.
        std::fs::set_permissions(
            &cfg.client_key_pem_path,
            std::fs::Permissions::from_mode(0o660),
        )
        .unwrap();
        assert!(matches!(
            cfg.validate_and_load().unwrap_err(),
            BootstrapError::ConfigValidation { .. }
        ));
    }

    #[test]
    fn rejects_control_characters_and_invalid_utf8_in_bearer_token() {
        let dir = local_test_dir("aifm-cfg-ctrl-tok").unwrap();
        let cfg = sample_config(dir.path());
        let bearer_path = cfg.bearer_token_path.as_ref().unwrap();

        std::fs::write(bearer_path, b"tok\x00en\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(bearer_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            cfg.validate_and_load().unwrap_err(),
            BootstrapError::ConfigValidation { .. }
        ));

        std::fs::write(bearer_path, b"tok\x1ben\n").unwrap();
        assert!(matches!(
            cfg.validate_and_load().unwrap_err(),
            BootstrapError::ConfigValidation { .. }
        ));

        std::fs::write(bearer_path, [0xff, 0xfe, b'\n']).unwrap();
        assert!(matches!(
            cfg.validate_and_load().unwrap_err(),
            BootstrapError::ConfigValidation { .. }
        ));
    }
}
