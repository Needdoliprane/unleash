// SPDX-License-Identifier: Apache-2.0
//! Configuration locale stricte du bootstrap worker AIFM (`ADR-24`).
//!
//! Sépare rigoureusement la configuration de confiance et réseau de l'installation des
//! coordonnées de la mission et du daemon local. Refuse tout chemin `.claude/` (`INV-046`),
//! toute origine hors liste blanche, toute URL non `HTTPS` ou porteuse d'identifiants/query/fragment,
//! et ne divulgue jamais le jeton porteur ni la clé privée client dans `Debug` (`INV-052`).

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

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
use crate::wire::{
    WorkerModelPolicy, parse_canonical_uuid, parse_prefixed_sha256, validate_egress_profile,
    validate_git_revision_40,
};
use crate::wire_v2::{validate_pod_uid, validate_strict_https_endpoint_url};
use crate::workspace_scope::{DataWorkspaceScope, DataWorkspaceSource};

/// Seuil minimal par défaut d'espace disque libre exigé sur `data_root` (`1 GiB`).
pub const DEFAULT_MIN_FREE_BYTES: u64 = 1_073_741_824;

/// Plancher minimal (ms) du délai configurable d'observation d'un état terminal local du run.
pub const MIN_RUN_OBSERVE_TIMEOUT_MS: u64 = 10;

/// Plafond maximal (ms) du délai configurable d'observation d'un état terminal local du run (`10 min`).
pub const MAX_RUN_OBSERVE_TIMEOUT_MS: u64 = 600_000;

/// Version de schéma optionnelle de la configuration JSON locale de bootstrap (`v1`).
pub const SCHEMA_BOOTSTRAP_CONFIG_V1: &str = "unleash.aifm-bootstrap-config.v1";

/// Version de schéma de la configuration JSON locale de bootstrap `worker-missions.v2`.
pub const SCHEMA_BOOTSTRAP_CONFIG_V2: &str = "unleash.aifm-bootstrap-config.v2";

/// Plafond de lecture pour le fichier JSON de configuration (`64 KiB`).
const MAX_CONFIG_FILE_BYTES: usize = 64 * 1024;

/// Plafond de lecture pour les fichiers PEM (`1 MiB`).
pub(crate) const MAX_PEM_FILE_BYTES: usize = 1024 * 1024;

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
    /// Délai maximal optionnel (ms) d'observation de l'état terminal du run local (`10..=600_000`, défaut `5_000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_observe_timeout_ms: Option<u64>,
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
            .field("run_observe_timeout_ms", &self.run_observe_timeout_ms)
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
    /// Autorisation explicite d'appel LLM externe (`false` en profil `Hector Local Pro`).
    pub allow_external: bool,
    /// Politique modèle locale optionnelle issue de la configuration v2.
    pub model_policy: Option<WorkerModelPolicy>,
    /// Profil egress optionnel issu de la configuration v2.
    pub egress_profile: Option<String>,
    /// Endpoint HTTPS optionnel du Tool Proxy `C15` pour la reprise Pod 2.
    pub tool_proxy_url: Option<String>,
    /// Identifiant `pod_uid` optionnel du Pod worker (`^[A-Za-z0-9._:-]{8,128}$`).
    pub pod_uid: Option<String>,
    /// Empreinte `checkpoint_digest` (`sha256:<64hex>`) attendue pour la reprise Pod 2.
    pub checkpoint_digest: Option<String>,
    /// Identifiant UUID optionnel du tenant associé (utilisé pour l'étanchéité de reprise checkpoint).
    pub tenant_id: Option<Uuid>,
    /// Périmètre immuable Workspace métier/données verrouillé au démarrage (`ovpt.workspaces.v1`, Mandat 55).
    pub data_workspace_scope: Option<DataWorkspaceScope>,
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
            .field("allow_external", &self.allow_external)
            .field("model_policy", &self.model_policy)
            .field("egress_profile", &self.egress_profile)
            .field(
                "tool_proxy_url",
                &self.tool_proxy_url.as_deref().map(redact_url_for_audit),
            )
            .field("pod_uid", &self.pod_uid)
            .field("checkpoint_digest", &self.checkpoint_digest)
            .field("tenant_id", &self.tenant_id)
            .field("data_workspace_scope", &self.data_workspace_scope)
            .finish()
    }
}

/// Configuration JSON v2 (`unleash.aifm-bootstrap-config.v2`) portant les contraintes de
/// souveraineté `worker-missions.v2` (`allow_external`, `model_policy`, `egress_profile`, `tool_proxy_url`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerBootstrapConfigV2 {
    /// Identifiant de contrat (`"unleash.aifm-bootstrap-config.v2"`).
    pub schema_version: String,
    /// Origine HTTPS exacte du service AIFM C12 (`https://hote[:port]`).
    pub base_url: String,
    /// Chemin du certificat CA racine du serveur AIFM.
    pub server_ca_pem_path: PathBuf,
    /// Chemin du certificat client mTLS.
    pub client_cert_pem_path: PathBuf,
    /// Chemin de la clé privée client mTLS.
    pub client_key_pem_path: PathBuf,
    /// Chemin optionnel du jeton court d'audience AIFM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token_path: Option<PathBuf>,
    /// Liste blanche explicite d'origines HTTPS autorisées.
    pub allowed_bootstrap_origins: Vec<String>,
    /// Identifiant UUID de l'installation AI-Guard attendue.
    #[serde(
        deserialize_with = "deserialize_uuid_strict",
        serialize_with = "serialize_uuid_canonical"
    )]
    pub expected_installation_id: Uuid,
    /// Empreinte SHA-256 attendue de la politique AI-Guard.
    pub expected_policy_digest: String,
    /// Empreinte SHA-256 attendue de l'image distribuable.
    pub expected_image_digest: String,
    /// SHA Git complet (40 hex minuscules).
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
    /// Répertoire de rendez-vous privé (`0700`).
    pub rendezvous_dir: PathBuf,
    /// Racine de données locale et inscriptible de `unleashd`.
    pub data_root: PathBuf,
    /// Chemin optionnel du fichier d'état `0600`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_file_path: Option<PathBuf>,
    /// Plancher optionnel d'espace libre en octets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_free_bytes: Option<u64>,
    /// Délai maximal optionnel (ms) d'observation de l'état terminal du run local (`10..=600_000`, défaut `5_000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_observe_timeout_ms: Option<u64>,
    /// Autorisation explicite d'appel LLM externe (`false` pour `Hector Local Pro`).
    pub allow_external: bool,
    /// Politique modèle locale (`local_only`, `forbidden` ou `allowed_bounded`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_policy: Option<WorkerModelPolicy>,
    /// Profil egress optionnel (`none`, `c12_only`, `connect_permits`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_profile: Option<String>,
    /// URL HTTPS optionnelle du Tool Proxy `C15` pour Pod 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_proxy_url: Option<String>,
    /// Référence de compte associée (profil appairé `Hector Local Pro`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_ref: Option<String>,
    /// Identifiant UUID du tenant associé.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_uuid_strict",
        serialize_with = "serialize_optional_uuid_canonical"
    )]
    pub tenant_id: Option<Uuid>,
    /// Génération de worker personnel associée (`>= 1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<i64>,
    /// Identifiant `pod_uid` optionnel du Pod worker (`^[A-Za-z0-9._:-]{8,128}$`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod_uid: Option<String>,
    /// Empreinte `checkpoint_digest` (`sha256:<64hex>`) attendue pour la reprise Pod 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_digest: Option<String>,
    /// Identifiant UUID non-nil du workspace métier/données (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_uuid_strict",
        serialize_with = "serialize_optional_uuid_canonical"
    )]
    pub data_workspace_id: Option<Uuid>,
    /// Slug canonique ASCII du workspace métier/données (`ovpt.workspaces.v1`, Mandat 55).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_workspace_slug: Option<String>,
    /// Autorise la lecture seule du workspace `public` selon la politique C12.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_public_workspace_read: Option<bool>,
    /// Identifiant UUID non-nil optionnel du workspace `public` du tenant.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_uuid_strict",
        serialize_with = "serialize_optional_uuid_canonical"
    )]
    pub public_workspace_id: Option<Uuid>,
}

impl fmt::Debug for WorkerBootstrapConfigV2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerBootstrapConfigV2")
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
            .field("run_observe_timeout_ms", &self.run_observe_timeout_ms)
            .field("allow_external", &self.allow_external)
            .field("model_policy", &self.model_policy)
            .field("egress_profile", &self.egress_profile)
            .field(
                "tool_proxy_url",
                &self.tool_proxy_url.as_deref().map(redact_url_for_audit),
            )
            .field("account_ref", &self.account_ref)
            .field("tenant_id", &self.tenant_id)
            .field("generation", &self.generation)
            .field("pod_uid", &self.pod_uid)
            .field("checkpoint_digest", &self.checkpoint_digest)
            .field("data_workspace_id", &self.data_workspace_id)
            .field("data_workspace_slug", &self.data_workspace_slug)
            .field(
                "allow_public_workspace_read",
                &self.allow_public_workspace_read,
            )
            .field("public_workspace_id", &self.public_workspace_id)
            .finish()
    }
}

impl WorkerBootstrapConfigV2 {
    /// Convertit la partie socle vers [`AifmBootstrapConfig`] en conservant les chemins et identifiants.
    #[must_use]
    pub fn as_v1_projection(&self) -> AifmBootstrapConfig {
        AifmBootstrapConfig {
            schema_version: Some(String::from(SCHEMA_BOOTSTRAP_CONFIG_V1)),
            base_url: self.base_url.clone(),
            server_ca_pem_path: self.server_ca_pem_path.clone(),
            client_cert_pem_path: self.client_cert_pem_path.clone(),
            client_key_pem_path: self.client_key_pem_path.clone(),
            bearer_token_path: self.bearer_token_path.clone(),
            allowed_bootstrap_origins: self.allowed_bootstrap_origins.clone(),
            expected_installation_id: self.expected_installation_id,
            expected_policy_digest: self.expected_policy_digest.clone(),
            expected_image_digest: self.expected_image_digest.clone(),
            unleash_revision: self.unleash_revision.clone(),
            mission_id: self.mission_id,
            attempt_id: self.attempt_id,
            rendezvous_dir: self.rendezvous_dir.clone(),
            data_root: self.data_root.clone(),
            state_file_path: self.state_file_path.clone(),
            min_free_bytes: self.min_free_bytes,
            run_observe_timeout_ms: self.run_observe_timeout_ms,
        }
    }

    /// Valide et charge la configuration v2 en appliquant la souveraineté `allow_external`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si la configuration viole les règles `v1` ou la politique
    /// `allow_external=false` / `local_only`.
    pub fn validate_and_load(
        &self,
    ) -> Result<(ValidatedAifmBootstrapConfig, LoadedTrustMaterial), BootstrapError> {
        if self.schema_version != SCHEMA_BOOTSTRAP_CONFIG_V2 {
            return Err(BootstrapError::ConfigValidation {
                reason: format!(
                    "schema_version '{}' inattendu (attendu '{SCHEMA_BOOTSTRAP_CONFIG_V2}')",
                    self.schema_version
                ),
            });
        }
        if self.model_policy == Some(WorkerModelPolicy::LocalOnly) && self.allow_external {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "incohérence de souveraineté : model_policy=local_only exige allow_external=false",
                ),
            });
        }
        if let Some(ref profile) = self.egress_profile {
            validate_egress_profile(profile).map_err(|reason| {
                BootstrapError::ConfigValidation {
                    reason: format!("egress_profile invalide : {reason}"),
                }
            })?;
            if !self.allow_external
                && matches!(
                    profile.as_str(),
                    "external_cloud" | "cloud" | "aifm_c14_relay"
                )
            {
                return Err(BootstrapError::ConfigValidation {
                    reason: format!(
                        "profil egress '{profile}' interdit lorsque allow_external=false"
                    ),
                });
            }
        }
        if let Some(gen_val) = self.generation
            && gen_val < 1
        {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from("generation doit être >= 1"),
            });
        }
        let normalized_proxy = match self.tool_proxy_url {
            Some(ref url) => Some(validate_strict_https_endpoint_url(url, "tool_proxy_url")?),
            None => None,
        };
        if let Some(ref pod_uid) = self.pod_uid {
            validate_pod_uid(pod_uid, "pod_uid").map_err(|_| BootstrapError::ConfigValidation {
                reason: String::from("pod_uid hors grammaire ^[A-Za-z0-9._:-]{8,128}$"),
            })?;
        }
        if let Some(ref ckpt_digest) = self.checkpoint_digest {
            parse_prefixed_sha256(ckpt_digest).map_err(|err| BootstrapError::ConfigValidation {
                reason: format!("checkpoint_digest invalide : {err}"),
            })?;
        }

        let cfg_ws_source = DataWorkspaceSource {
            data_workspace_id: self.data_workspace_id.map(|id| id.hyphenated().to_string()),
            data_workspace_slug: self.data_workspace_slug.clone(),
            allow_public_workspace_read: self.allow_public_workspace_read,
            public_workspace_id: self
                .public_workspace_id
                .map(|id| id.hyphenated().to_string()),
        };

        let v1 = self.as_v1_projection();
        let (mut validated, material) =
            v1.validate_and_load_with_workspace_source(Some(&cfg_ws_source))?;
        validated.trust.allow_external = self.allow_external;
        validated.trust.model_policy = self.model_policy;
        validated
            .trust
            .egress_profile
            .clone_from(&self.egress_profile);
        validated.trust.tool_proxy_url = normalized_proxy;
        validated.trust.pod_uid.clone_from(&self.pod_uid);
        validated
            .trust
            .checkpoint_digest
            .clone_from(&self.checkpoint_digest);
        validated.trust.tenant_id = self.tenant_id;
        Ok((validated, material))
    }
}

/// Configuration bootstrap unifiée `v1` (`ADR-24`) ou `v2` (`ADR-25`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "Configuration bootstrap chargée une seule fois au démarrage du worker ; préserve la compatibilité API publique V1/V2 sans double indirection."
)]
pub enum WorkerBootstrapConfig {
    /// Configuration historique `unleash.aifm-bootstrap-config.v1`.
    V1(AifmBootstrapConfig),
    /// Configuration étendue `unleash.aifm-bootstrap-config.v2` (`allow_external`, `model_policy`).
    V2(WorkerBootstrapConfigV2),
}

impl From<AifmBootstrapConfig> for WorkerBootstrapConfig {
    fn from(value: AifmBootstrapConfig) -> Self {
        Self::V1(value)
    }
}

impl From<WorkerBootstrapConfigV2> for WorkerBootstrapConfig {
    fn from(value: WorkerBootstrapConfigV2) -> Self {
        Self::V2(value)
    }
}

impl WorkerBootstrapConfig {
    /// Charge strictement une configuration JSON `v1` ou `v2` depuis `path`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si le chemin est sous `.claude/`, le JSON contient une clé
    /// dupliquée/inconnue ou un profil appairé sans mission est passé directement.
    pub fn load_from_path(path: &Path) -> Result<Self, BootstrapError> {
        check_not_claude_path(path)?;
        let raw = read_bounded_utf8_file(path, MAX_CONFIG_FILE_BYTES, "read_bootstrap_config")?;
        let probe: serde_json::Value =
            from_json_str_strict(&raw).map_err(|err| BootstrapError::ConfigValidation {
                reason: format!("configuration JSON bootstrap invalide : {err}"),
            })?;
        match probe
            .get("schema_version")
            .and_then(serde_json::Value::as_str)
        {
            None | Some(SCHEMA_BOOTSTRAP_CONFIG_V1) => {
                let cfg: AifmBootstrapConfig =
                    from_json_str_strict(&raw).map_err(|err| BootstrapError::ConfigValidation {
                        reason: format!("configuration JSON bootstrap v1 invalide : {err}"),
                    })?;
                Ok(Self::V1(cfg))
            }
            Some(SCHEMA_BOOTSTRAP_CONFIG_V2) => {
                let cfg: WorkerBootstrapConfigV2 =
                    from_json_str_strict(&raw).map_err(|err| BootstrapError::ConfigValidation {
                        reason: format!("configuration JSON bootstrap v2 invalide : {err}"),
                    })?;
                Ok(Self::V2(cfg))
            }
            Some("unleash.hector-local-pro-config.v1") => Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "profil appairé Hector Local Pro sans mission_id/attempt_id : lier une mission v2 avant exécution",
                ),
            }),
            Some(other) => Err(BootstrapError::ConfigValidation {
                reason: format!(
                    "schema_version bootstrap inattendu '{other}' (attendu '{SCHEMA_BOOTSTRAP_CONFIG_V1}' ou '{SCHEMA_BOOTSTRAP_CONFIG_V2}')"
                ),
            }),
        }
    }

    /// Valide la configuration et charge le matériel mTLS protégé.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] en cas de violation de confiance, stockage ou souveraineté.
    pub fn validate_and_load(
        &self,
    ) -> Result<(ValidatedAifmBootstrapConfig, LoadedTrustMaterial), BootstrapError> {
        match self {
            Self::V1(cfg) => cfg.validate_and_load(),
            Self::V2(cfg) => cfg.validate_and_load(),
        }
    }

    /// Identifiant de mission configuré.
    #[must_use]
    pub const fn mission_id(&self) -> Uuid {
        match self {
            Self::V1(cfg) => cfg.mission_id,
            Self::V2(cfg) => cfg.mission_id,
        }
    }

    /// Identifiant de tentative configuré.
    #[must_use]
    pub const fn attempt_id(&self) -> Uuid {
        match self {
            Self::V1(cfg) => cfg.attempt_id,
            Self::V2(cfg) => cfg.attempt_id,
        }
    }

    /// Répertoire de rendez-vous configuré.
    #[must_use]
    pub fn rendezvous_dir(&self) -> &Path {
        match self {
            Self::V1(cfg) => &cfg.rendezvous_dir,
            Self::V2(cfg) => &cfg.rendezvous_dir,
        }
    }

    /// Chemin optionnel du fichier d'état `0600`.
    #[must_use]
    pub fn state_file_path(&self) -> Option<&Path> {
        match self {
            Self::V1(cfg) => cfg.state_file_path.as_deref(),
            Self::V2(cfg) => cfg.state_file_path.as_deref(),
        }
    }

    /// Indique si les appels externes vers `aifm_c14_relay` sont autorisés.
    #[must_use]
    pub const fn allow_external(&self) -> bool {
        match self {
            Self::V1(_) => true,
            Self::V2(cfg) => cfg.allow_external,
        }
    }

    /// Politique modèle explicite configurée, le cas échéant.
    #[must_use]
    pub const fn model_policy(&self) -> Option<WorkerModelPolicy> {
        match self {
            Self::V1(_) => None,
            Self::V2(cfg) => cfg.model_policy,
        }
    }

    /// URL HTTPS optionnelle du Tool Proxy `C15`.
    #[must_use]
    pub fn tool_proxy_url(&self) -> Option<&str> {
        match self {
            Self::V1(_) => None,
            Self::V2(cfg) => cfg.tool_proxy_url.as_deref(),
        }
    }

    /// Identifiant `pod_uid` optionnel configuré pour ce Pod worker.
    #[must_use]
    pub fn pod_uid(&self) -> Option<&str> {
        match self {
            Self::V1(_) => None,
            Self::V2(cfg) => cfg.pod_uid.as_deref(),
        }
    }

    /// Empreinte `checkpoint_digest` optionnelle configurée pour la reprise Pod 2.
    #[must_use]
    pub fn checkpoint_digest(&self) -> Option<&str> {
        match self {
            Self::V1(_) => None,
            Self::V2(cfg) => cfg.checkpoint_digest.as_deref(),
        }
    }

    /// Délai configuré d'observation d'état terminal du run local (`run_observe_timeout_ms`).
    #[must_use]
    pub fn run_observe_timeout(&self) -> Option<std::time::Duration> {
        let ms = match self {
            Self::V1(cfg) => cfg.run_observe_timeout_ms,
            Self::V2(cfg) => cfg.run_observe_timeout_ms,
        };
        ms.map(std::time::Duration::from_millis)
    }

    /// Projection `AifmBootstrapConfig` compatible avec les routines `bootstrap` existantes.
    #[must_use]
    pub fn as_v1_projection(&self) -> AifmBootstrapConfig {
        match self {
            Self::V1(cfg) => cfg.clone(),
            Self::V2(cfg) => cfg.as_v1_projection(),
        }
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
        self.validate_and_load_with_workspace_source(None)
    }

    pub(crate) fn validate_and_load_with_workspace_source(
        &self,
        workspace_source: Option<&DataWorkspaceSource>,
    ) -> Result<(ValidatedAifmBootstrapConfig, LoadedTrustMaterial), BootstrapError> {
        let trust = self.validate_trust_config(workspace_source)?;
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

    fn validate_trust_config(
        &self,
        workspace_source: Option<&DataWorkspaceSource>,
    ) -> Result<InstallationTrustConfig, BootstrapError> {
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
        let _ =
            validate_confined_file_path(&self.client_key_pem_path, "client_key_pem_path", false)?;
        if let Some(ref token_path) = self.bearer_token_path {
            let _ = validate_bearer_token_path(token_path)?;
        }

        let data_workspace_scope =
            DataWorkspaceScope::resolve_from_process_env(workspace_source, false)?;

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
            allow_external: true,
            model_policy: None,
            egress_profile: None,
            tool_proxy_url: None,
            pod_uid: None,
            checkpoint_digest: None,
            tenant_id: None,
            data_workspace_scope,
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
        if let Some(timeout_ms) = self.run_observe_timeout_ms {
            validate_run_observe_timeout_ms(timeout_ms)?;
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
        )?;
        let server_ca_pem = std::mem::take(&mut *server_ca_buf);
        let cert_pem = read_bounded_bytes_checked(
            &self.client_cert_pem_path,
            MAX_PEM_FILE_BYTES,
            "read_client_cert_pem",
        )?;
        let key_pem = read_private_secret_bytes(
            &self.client_key_pem_path,
            "client_key_pem_path",
            MAX_PEM_FILE_BYTES,
            0,
            false,
            "read_client_key_pem",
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
    if host.is_empty() || parsed.port() == Some(0) {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} avec hôte vide ou port 0 interdit ({redacted})"),
        });
    }
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare_host.parse::<std::net::IpAddr>()
        && unleash_protocol::is_forbidden_remote_ip(ip)
    {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "{field_name} interdit les adresses IP IMDS/link-local, non spécifiées, broadcast ou multicast ({redacted})"
            ),
        });
    }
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

pub(crate) fn check_not_claude_path(path: &Path) -> Result<(), BootstrapError> {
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

/// Valide le délai configurable d'observation d'état terminal du run local (`10..=600_000` ms).
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] si `timeout_ms` est hors borne.
pub fn validate_run_observe_timeout_ms(
    timeout_ms: u64,
) -> Result<std::time::Duration, BootstrapError> {
    if !(MIN_RUN_OBSERVE_TIMEOUT_MS..=MAX_RUN_OBSERVE_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "run_observe_timeout_ms ({timeout_ms}) hors plage autorisée [{MIN_RUN_OBSERVE_TIMEOUT_MS}..={MAX_RUN_OBSERVE_TIMEOUT_MS}]"
            ),
        });
    }
    Ok(std::time::Duration::from_millis(timeout_ms))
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

pub(crate) fn read_bounded_bytes_checked(
    path: &Path,
    max_bytes: usize,
    op: &'static str,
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

pub(crate) fn read_bounded_utf8_file(
    path: &Path,
    max_bytes: usize,
    op: &'static str,
) -> Result<String, BootstrapError> {
    let mut bytes = read_bounded_bytes_checked(path, max_bytes, op)?;
    String::from_utf8(std::mem::take(&mut *bytes)).map_err(|_| BootstrapError::ConfigValidation {
        reason: format!("fichier '{}' non UTF-8", path.display()),
    })
}

pub(crate) fn validate_confined_file_path<'a>(
    path: &'a Path,
    field_name: &'static str,
    require_absolute: bool,
) -> Result<(&'a Path, &'a OsStr), BootstrapError> {
    check_not_claude_path(path)?;
    if require_absolute && !path.is_absolute() {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} doit être un chemin absolu"),
        });
    }
    let encoded = path.as_os_str().as_encoded_bytes();
    if encoded.contains(&0)
        || encoded.ends_with(b"/")
        || encoded.windows(2).any(|pair| pair == b"//")
    {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} non normalisé ou mal formé"),
        });
    }
    if path
        .components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} interdit les segments '.' et '..'"),
        });
    }
    let Some(file_name) = path.file_name() else {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} sans nom de fichier"),
        });
    };
    if file_name == "." || file_name == ".." {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} invalide"),
        });
    }
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ if !require_absolute => Path::new("."),
        _ => {
            return Err(BootstrapError::ConfigValidation {
                reason: format!("{field_name} sans répertoire parent"),
            });
        }
    };
    Ok((parent, file_name))
}

/// Valide syntaxiquement un chemin de jeton Bearer projeté : hors `.claude/`, absolu,
/// sans NUL, normalisé (aucun `.`, `..`, `//` ou `/` terminal) et doté d'un parent/nom valides.
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] ou [`BootstrapError::Platform`] si le chemin
/// viole l'une des bornes de confinement.
pub fn validate_bearer_token_path(path: &Path) -> Result<(&Path, &OsStr), BootstrapError> {
    validate_confined_file_path(path, "bearer_token_path", true)
}

#[cfg(target_os = "macos")]
const fn raw_mode_to_u32(raw: rustix::fs::RawMode) -> u32 {
    raw as u32
}

#[cfg(all(unix, not(target_os = "macos")))]
const fn raw_mode_to_u32(raw: rustix::fs::RawMode) -> u32 {
    raw
}

/// Lit et valide un jeton d'appairage Hector (`--hector-intent-file`) depuis un fichier local
/// confiné (`O_NOFOLLOW`, `nlink == 1`, UID propriétaire, permissions strictes `0400`/`0600`,
/// `1..=MAX_PAIRING_REF_BYTES` octets UTF-8 ASCII `[!-~]`).
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] ou [`BootstrapError::Platform`] si le chemin,
/// les permissions (`0644`/`0640`/`0440` refusées) ou la syntaxe échouent, sans jamais exposer le jeton.
pub fn read_hector_intent_file(
    path: &Path,
) -> Result<crate::pair::RedactedPairingRef, BootstrapError> {
    let raw_bytes = read_private_secret_bytes_with_modes(
        path,
        "hector_intent_file",
        crate::pair::MAX_PAIRING_REF_BYTES,
        4,
        false,
        "read_hector_intent",
        false,
    )?;
    crate::pair::parse_hector_intent_bytes(&raw_bytes)
}

/// Lit et valide le jeton Bearer projeté à chaque requête HTTP sans jamais exposer le secret.
///
/// Sous Linux, utilise `rustix::fs::openat2` avec `RESOLVE_BENEATH | RESOLVE_NO_XDEV | RESOLVE_NO_MAGICLINKS`
/// pour confiner strictement la résolution au répertoire de montage (y compris les liens symboliques
/// Kubernetes `..data/token`) sans aucun `unsafe`. Hors Linux sur Unix, vérifie la containment
/// canonique parent/cible et l'identité `(dev, ino)` après `openat`.
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] ou [`BootstrapError::Platform`] si le chemin,
/// les liens symboliques, le type/nombre de liens (`nlink == 1`), le propriétaire, les
/// permissions (`0400`/`0600`/`0440`/`0640`), la taille (`1..=8192`) ou l'encodage échouent.
pub fn read_bearer_token_file(path: &Path) -> Result<Zeroizing<String>, BootstrapError> {
    let raw_bytes = read_private_secret_bytes(
        path,
        "bearer_token_path",
        MAX_BEARER_TOKEN_BYTES,
        4,
        true,
        "read_bearer_token",
    )?;
    parse_and_validate_bearer_bytes(&raw_bytes)
}

fn read_private_secret_bytes(
    path: &Path,
    field_name: &'static str,
    max_bytes: usize,
    size_slack_bytes: usize,
    require_absolute: bool,
    op: &'static str,
) -> Result<Zeroizing<Vec<u8>>, BootstrapError> {
    read_private_secret_bytes_with_modes(
        path,
        field_name,
        max_bytes,
        size_slack_bytes,
        require_absolute,
        op,
        true,
    )
}

fn read_private_secret_bytes_with_modes(
    path: &Path,
    field_name: &'static str,
    max_bytes: usize,
    size_slack_bytes: usize,
    require_absolute: bool,
    op: &'static str,
    allow_group_read: bool,
) -> Result<Zeroizing<Vec<u8>>, BootstrapError> {
    let (parent, file_name) = validate_confined_file_path(path, field_name, require_absolute)?;
    let max_read_bytes = max_bytes.saturating_add(size_slack_bytes);

    #[cfg(unix)]
    {
        let _ = op;
        read_private_secret_bytes_confined_unix(
            parent,
            file_name,
            path,
            field_name,
            max_bytes,
            max_read_bytes,
            allow_group_read,
        )
    }

    #[cfg(not(unix))]
    {
        let _ = (parent, file_name, field_name, max_bytes, allow_group_read);
        read_bounded_bytes_checked(path, max_read_bytes, op)
    }
}

#[cfg(unix)]
fn read_private_secret_bytes_confined_unix(
    parent: &Path,
    file_name: &OsStr,
    full_path: &Path,
    field_name: &'static str,
    max_reported_bytes: usize,
    max_read_bytes: usize,
    allow_group_read: bool,
) -> Result<Zeroizing<Vec<u8>>, BootstrapError> {
    use rustix::fs::{FileType, Mode, OFlags, fstat, open};

    let dir_fd = open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| BootstrapError::ConfigValidation {
        reason: format!(
            "répertoire de {field_name} inaccessible ou lien symbolique interdit : {}",
            std::io::Error::from(err)
        ),
    })?;
    let dir_stat = fstat(&dir_fd).map_err(|err| BootstrapError::ConfigValidation {
        reason: format!(
            "fstat du répertoire de {field_name} impossible : {}",
            std::io::Error::from(err)
        ),
    })?;
    let expected_uid = unleash_platform::effective_uid();
    if FileType::from_raw_mode(dir_stat.st_mode) != FileType::Directory
        || (dir_stat.st_uid != expected_uid && dir_stat.st_uid != 0)
    {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("répertoire de {field_name} invalide ou non propriétaire"),
        });
    }

    let fd = open_confined_secret_fd(
        &dir_fd,
        parent,
        file_name,
        full_path,
        field_name,
        allow_group_read,
    )?;
    let st = fstat(&fd).map_err(|err| BootstrapError::ConfigValidation {
        reason: format!(
            "fstat du fichier {field_name} impossible : {}",
            std::io::Error::from(err)
        ),
    })?;
    validate_private_secret_metadata_with_modes(
        rustix::fs::FileType::from_raw_mode(st.st_mode) == rustix::fs::FileType::RegularFile,
        st.st_nlink == 1,
        st.st_uid,
        expected_uid,
        raw_mode_to_u32(st.st_mode) & 0o7777,
        st.st_size,
        field_name,
        max_reported_bytes,
        max_read_bytes,
        allow_group_read,
    )?;

    let mut buf = Zeroizing::new(Vec::new());
    let limit = u64::try_from(max_read_bytes.saturating_add(1)).unwrap_or(u64::MAX);
    File::from(fd)
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(|err| BootstrapError::ConfigValidation {
            reason: format!("lecture de {field_name} impossible : {err}"),
        })?;
    if buf.is_empty() || buf.len() > max_read_bytes {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} vide ou supérieur à {max_reported_bytes} octets"),
        });
    }
    Ok(buf)
}

#[cfg(all(unix, test))]
#[expect(
    clippy::too_many_arguments,
    reason = "Validation unifiée directe de l'ensemble des attributs fstat avant lecture secrète"
)]
fn validate_private_secret_metadata(
    is_regular_file: bool,
    has_single_link: bool,
    uid: u32,
    expected_uid: u32,
    mode: u32,
    size: i64,
    field_name: &'static str,
    max_reported_bytes: usize,
    max_read_bytes: usize,
) -> Result<(), BootstrapError> {
    validate_private_secret_metadata_with_modes(
        is_regular_file,
        has_single_link,
        uid,
        expected_uid,
        mode,
        size,
        field_name,
        max_reported_bytes,
        max_read_bytes,
        true,
    )
}

#[cfg(unix)]
#[expect(
    clippy::too_many_arguments,
    reason = "Validation unifiée directe de l'ensemble des attributs fstat avant lecture secrète"
)]
fn validate_private_secret_metadata_with_modes(
    is_regular_file: bool,
    has_single_link: bool,
    uid: u32,
    expected_uid: u32,
    mode: u32,
    size: i64,
    field_name: &'static str,
    max_reported_bytes: usize,
    max_read_bytes: usize,
    allow_group_read: bool,
) -> Result<(), BootstrapError> {
    if !is_regular_file {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} doit désigner un fichier régulier"),
        });
    }
    if !has_single_link {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} refuse les liens matériels multiples (nlink != 1)"),
        });
    }
    if uid != expected_uid && uid != 0 {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "propriétaire invalide sur {field_name} (UID {uid} != {expected_uid}/0)"
            ),
        });
    }
    let mode_ok = if allow_group_read {
        matches!(mode, 0o400 | 0o600 | 0o440 | 0o640)
    } else {
        matches!(mode, 0o400 | 0o600)
    };
    if !mode_ok {
        let expected_modes = if allow_group_read {
            "0400/0600/0440/0640"
        } else {
            "0400/0600"
        };
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "permissions refusées ({mode:04o}) sur {field_name} (attendu {expected_modes})"
            ),
        });
    }
    let max_file_len = i64::try_from(max_read_bytes).unwrap_or(i64::MAX);
    if size <= 0 || size > max_file_len {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field_name} vide ou supérieur à {max_reported_bytes} octets"),
        });
    }
    Ok(())
}

fn parse_and_validate_bearer_bytes(raw_bytes: &[u8]) -> Result<Zeroizing<String>, BootstrapError> {
    let raw_str = std::str::from_utf8(raw_bytes).map_err(|_| BootstrapError::ConfigValidation {
        reason: String::from("jeton porteur non UTF-8"),
    })?;
    let trimmed = raw_str.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty()
        || trimmed.len() > MAX_BEARER_TOKEN_BYTES
        || !trimmed.is_ascii()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "jeton porteur vide, non ASCII, > {MAX_BEARER_TOKEN_BYTES} octets \
                 ou contenant un caractère de contrôle ou un blanc"
            ),
        });
    }
    Ok(Zeroizing::new(trimmed.to_owned()))
}

#[cfg(target_os = "linux")]
fn open_confined_secret_fd(
    dir_fd: &rustix::fd::OwnedFd,
    _parent: &Path,
    file_name: &OsStr,
    _full_path: &Path,
    field_name: &'static str,
    allow_confined_symlinks: bool,
) -> Result<rustix::fd::OwnedFd, BootstrapError> {
    use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};

    let resolve = if allow_confined_symlinks {
        ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_MAGICLINKS
    } else {
        ResolveFlags::BENEATH
            | ResolveFlags::NO_XDEV
            | ResolveFlags::NO_MAGICLINKS
            | ResolveFlags::NO_SYMLINKS
    };
    openat2(
        dir_fd,
        file_name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
        resolve,
    )
    .map_err(|err| BootstrapError::ConfigValidation {
        reason: format!(
            "ouverture confinée openat2(BENEATH|NO_XDEV|NO_MAGICLINKS) de {field_name} refusée : {}",
            std::io::Error::from(err)
        ),
    })
}

#[cfg(all(unix, not(target_os = "linux")))]
fn open_confined_secret_fd(
    dir_fd: &rustix::fd::OwnedFd,
    parent: &Path,
    file_name: &OsStr,
    full_path: &Path,
    field_name: &'static str,
    allow_confined_symlinks: bool,
) -> Result<rustix::fd::OwnedFd, BootstrapError> {
    use std::os::unix::fs::MetadataExt as _;

    use rustix::fs::{Mode, OFlags, openat};

    if !allow_confined_symlinks {
        let fd = openat(
            dir_fd,
            file_name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|err| BootstrapError::ConfigValidation {
            reason: format!(
                "ouverture confinée O_NOFOLLOW de {field_name} refusée : {}",
                std::io::Error::from(err)
            ),
        })?;
        return Ok(fd);
    }

    // Hors Linux (`openat2` indisponible), confiner par canonicalisation parent/cible et vérification (dev, ino).
    let canon_parent =
        std::fs::canonicalize(parent).map_err(|err| BootstrapError::ConfigValidation {
            reason: format!("répertoire parent de {field_name} non résoluble : {err}"),
        })?;
    let canon_target =
        std::fs::canonicalize(full_path).map_err(|err| BootstrapError::ConfigValidation {
            reason: format!("{field_name} non résoluble ou boucle de liens : {err}"),
        })?;
    if !canon_target.starts_with(&canon_parent) {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "lien symbolique de {field_name} sortant du répertoire de montage refusé"
            ),
        });
    }
    let expected_meta = std::fs::symlink_metadata(&canon_target).map_err(|err| {
        BootstrapError::ConfigValidation {
            reason: format!("stat de {field_name} impossible : {err}"),
        }
    })?;
    let fd = openat(
        dir_fd,
        file_name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|err| BootstrapError::ConfigValidation {
        reason: format!(
            "ouverture openat de {field_name} refusée : {}",
            std::io::Error::from(err)
        ),
    })?;
    let file = std::fs::File::from(fd);
    let actual_meta = file
        .metadata()
        .map_err(|err| BootstrapError::ConfigValidation {
            reason: format!("fstat de {field_name} ouvert impossible : {err}"),
        })?;
    if actual_meta.dev() != expected_meta.dev() || actual_meta.ino() != expected_meta.ino() {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("changement concurrent de {field_name} détecté à l'ouverture"),
        });
    }
    Ok(rustix::fd::OwnedFd::from(file))
}

pub(crate) fn deserialize_uuid_strict<'de, D>(deserializer: D) -> Result<Uuid, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    parse_canonical_uuid(&raw).map_err(serde::de::Error::custom)
}

pub(crate) fn serialize_uuid_canonical<S>(uuid: &Uuid, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&uuid.hyphenated().to_string())
}

pub(crate) fn deserialize_optional_uuid_strict<'de, D>(
    deserializer: D,
) -> Result<Option<Uuid>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    raw.map(|text| parse_canonical_uuid(&text).map_err(serde::de::Error::custom))
        .transpose()
}

#[expect(
    clippy::ref_option,
    reason = "Signature imposée par serde(serialize_with) sur Option<Uuid>"
)]
pub(crate) fn serialize_optional_uuid_canonical<S>(
    uuid: &Option<Uuid>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match uuid {
        Some(value) => serializer.serialize_some(&value.hyphenated().to_string()),
        None => serializer.serialize_none(),
    }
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
            run_observe_timeout_ms: None,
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

    #[cfg(unix)]
    #[test]
    fn projected_bearer_token_supports_k8s_data_rotation_and_rejects_escapes_hardlinks_and_bad_paths()
     {
        let dir = local_test_dir("aifm-cfg-projected").unwrap();
        let mount = dir.path().join("mount");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&mount).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(mount.join("..version1")).unwrap();
        std::fs::create_dir_all(mount.join("..version2")).unwrap();

        let v1_tok = mount.join("..version1/token");
        let v2_tok = mount.join("..version2/token");
        std::fs::write(&v1_tok, b"synthetic.first.jwt").unwrap();
        std::fs::write(&v2_tok, b"synthetic.second.jwt").unwrap();
        std::fs::set_permissions(&v1_tok, std::fs::Permissions::from_mode(0o440)).unwrap();
        std::fs::set_permissions(&v2_tok, std::fs::Permissions::from_mode(0o400)).unwrap();

        std::os::unix::fs::symlink("..version1", mount.join("..data")).unwrap();
        let token_link = mount.join("token");
        std::os::unix::fs::symlink("..data/token", &token_link).unwrap();

        assert_eq!(
            read_bearer_token_file(&token_link).unwrap().as_str(),
            "synthetic.first.jwt"
        );

        std::os::unix::fs::symlink("..version2", mount.join("..new")).unwrap();
        std::fs::rename(mount.join("..new"), mount.join("..data")).unwrap();
        assert_eq!(
            read_bearer_token_file(&token_link).unwrap().as_str(),
            "synthetic.second.jwt"
        );

        let outside_tok = outside.join("token");
        std::fs::write(&outside_tok, b"synthetic.outside.jwt").unwrap();
        std::fs::set_permissions(&outside_tok, std::fs::Permissions::from_mode(0o600)).unwrap();

        std::os::unix::fs::symlink(&outside_tok, mount.join("abs-escape")).unwrap();
        std::os::unix::fs::symlink("../outside/token", mount.join("rel-escape")).unwrap();
        std::fs::hard_link(&outside_tok, mount.join("hardlink")).unwrap();
        std::os::unix::fs::symlink("loop-link", mount.join("loop-link")).unwrap();
        std::fs::create_dir_all(mount.join("subdir")).unwrap();
        let non_ascii = mount.join("nonascii");
        std::fs::write(&non_ascii, "é".as_bytes()).unwrap();
        std::fs::set_permissions(&non_ascii, std::fs::Permissions::from_mode(0o600)).unwrap();

        for bad in [
            PathBuf::from("relative/token"),
            mount.join("../mount/token"),
            mount.join("abs-escape"),
            mount.join("rel-escape"),
            mount.join("hardlink"),
            mount.join("loop-link"),
            mount.join("subdir"),
            non_ascii,
            mount.join("missing"),
        ] {
            let err = read_bearer_token_file(&bad).unwrap_err();
            assert!(!format!("{err}").contains("synthetic"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn client_key_pem_enforces_nlink_exact_modes_and_owner_checks() {
        let dir = local_test_dir("aifm-cfg-key-modes").unwrap();
        let base_cfg = sample_config(dir.path());

        // Quatre modes autorisés (`0400`, `0600`, `0440`, `0640`) -> OK.
        for allowed in [0o400, 0o600, 0o440, 0o640] {
            std::fs::set_permissions(
                &base_cfg.client_key_pem_path,
                PermissionsExt::from_mode(allowed),
            )
            .unwrap();
            assert!(
                base_cfg.validate_and_load().is_ok(),
                "mode {allowed:04o} doit être accepté"
            );
        }
        std::fs::set_permissions(
            &base_cfg.client_key_pem_path,
            PermissionsExt::from_mode(0o600),
        )
        .unwrap();

        // Modes hors {0400, 0600, 0440, 0640} -> refusés (y compris 0700 / 0444 / 0450 / 0644 / 0660).
        for forbidden in [0o700, 0o444, 0o450, 0o644, 0o660] {
            std::fs::set_permissions(
                &base_cfg.client_key_pem_path,
                PermissionsExt::from_mode(forbidden),
            )
            .unwrap();
            assert!(
                matches!(
                    base_cfg.validate_and_load().unwrap_err(),
                    BootstrapError::ConfigValidation { .. }
                ),
                "mode {forbidden:04o} doit être refusé sur la clé privée mTLS"
            );
        }
        std::fs::set_permissions(
            &base_cfg.client_key_pem_path,
            PermissionsExt::from_mode(0o600),
        )
        .unwrap();

        // Lien matériel multiple (`nlink == 2`) -> refusé avant lecture.
        let key_hl = dir.path().join("client-key.hardlink");
        std::fs::hard_link(&base_cfg.client_key_pem_path, &key_hl).unwrap();
        assert!(matches!(
            base_cfg.validate_and_load().unwrap_err(),
            BootstrapError::ConfigValidation { .. }
        ));
        std::fs::remove_file(&key_hl).unwrap();

        // Contrôle propriétaire (UID effectif ou root 0) et fichier non régulier sur les métadonnées secrètes.
        assert!(
            validate_private_secret_metadata(
                true,
                true,
                0,
                1000,
                0o400,
                64,
                "client_key_pem_path",
                MAX_PEM_FILE_BYTES,
                MAX_PEM_FILE_BYTES,
            )
            .is_ok()
        );
        assert!(matches!(
            validate_private_secret_metadata(
                true,
                true,
                1001,
                1000,
                0o600,
                64,
                "client_key_pem_path",
                MAX_PEM_FILE_BYTES,
                MAX_PEM_FILE_BYTES,
            ),
            Err(BootstrapError::ConfigValidation { .. })
        ));
        assert!(matches!(
            validate_private_secret_metadata(
                false,
                true,
                1000,
                1000,
                0o600,
                64,
                "client_key_pem_path",
                MAX_PEM_FILE_BYTES,
                MAX_PEM_FILE_BYTES,
            ),
            Err(BootstrapError::ConfigValidation { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn client_key_pem_supports_confined_k8s_symlinks_and_rejects_escapes() {
        let dir = local_test_dir("aifm-cfg-key-k8s").unwrap();
        let base_cfg = sample_config(dir.path());

        let mount = dir.path().join("key-mount");
        let outside = dir.path().join("key-outside");
        std::fs::create_dir_all(mount.join("..v1")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let v1_key = mount.join("..v1/tls.key");
        std::fs::write(&v1_key, b"PROJECTED-SECRET-KEY-V1").unwrap();
        std::fs::set_permissions(&v1_key, PermissionsExt::from_mode(0o440)).unwrap();
        std::os::unix::fs::symlink("..v1", mount.join("..data")).unwrap();
        let projected_key = mount.join("tls.key");
        std::os::unix::fs::symlink("..data/tls.key", &projected_key).unwrap();

        let mut projected_cfg = base_cfg.clone();
        projected_cfg.client_key_pem_path = projected_key;
        assert!(projected_cfg.validate_and_load().is_ok());

        let outside_key = outside.join("tls.key");
        std::fs::write(&outside_key, b"OUTSIDE-SECRET-KEY").unwrap();
        std::fs::set_permissions(&outside_key, PermissionsExt::from_mode(0o600)).unwrap();
        let escape_link = mount.join("escape.key");
        std::os::unix::fs::symlink("../key-outside/tls.key", &escape_link).unwrap();

        let mut escape_cfg = base_cfg;
        escape_cfg.client_key_pem_path = escape_link;
        assert!(matches!(
            escape_cfg.validate_and_load().unwrap_err(),
            BootstrapError::ConfigValidation { .. }
        ));
    }

    #[test]
    fn worker_config_v2_enforces_local_pro_sovereignty_and_strict_tool_proxy_url() {
        let dir = local_test_dir("aifm-cfg-v2").unwrap();
        let (ca, cert, key, tok, rdv, data) = write_min_files(dir.path());
        let cfg_path = dir.path().join("worker-v2.json");

        let mut cfg = WorkerBootstrapConfigV2 {
            schema_version: String::from(SCHEMA_BOOTSTRAP_CONFIG_V2),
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
            state_file_path: Some(dir.path().join("state.json")),
            min_free_bytes: Some(1_024),
            run_observe_timeout_ms: None,
            allow_external: false,
            model_policy: Some(WorkerModelPolicy::LocalOnly),
            egress_profile: Some(String::from("c12_only")),
            tool_proxy_url: Some(String::from(
                "https://127.0.0.1:9443/internal/v1/tool-proxy/execute",
            )),
            account_ref: Some(String::from("acct-local-1")),
            tenant_id: Some(Uuid::from_u128(0x40)),
            generation: Some(1),
            pod_uid: Some(String::from("pod-local-pro-001")),
            checkpoint_digest: None,
            data_workspace_id: None,
            data_workspace_slug: None,
            allow_public_workspace_read: None,
            public_workspace_id: None,
        };
        std::fs::write(&cfg_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
        let loaded = WorkerBootstrapConfig::load_from_path(&cfg_path).unwrap();
        assert!(!loaded.allow_external());
        assert_eq!(loaded.model_policy(), Some(WorkerModelPolicy::LocalOnly));
        let (validated, _mat) = loaded.validate_and_load().unwrap();
        assert!(!validated.trust.allow_external);
        assert_eq!(
            validated.trust.model_policy,
            Some(WorkerModelPolicy::LocalOnly)
        );
        assert_eq!(
            validated.trust.tool_proxy_url.as_deref(),
            Some("https://127.0.0.1:9443/internal/v1/tool-proxy/execute")
        );

        // model_policy=local_only + allow_external=true -> incohérence refusée.
        cfg.allow_external = true;
        assert!(matches!(
            cfg.validate_and_load().unwrap_err(),
            BootstrapError::ConfigValidation { .. }
        ));
        cfg.allow_external = false;

        // egress_profile=external_cloud avec allow_external=false -> refusé.
        cfg.egress_profile = Some(String::from("external_cloud"));
        assert!(matches!(
            cfg.validate_and_load().unwrap_err(),
            BootstrapError::ConfigValidation { .. }
        ));
        cfg.egress_profile = Some(String::from("c12_only"));

        // tool_proxy_url non HTTPS -> refusé.
        cfg.tool_proxy_url = Some(String::from("http://127.0.0.1:9443/execute"));
        assert!(matches!(
            cfg.validate_and_load().unwrap_err(),
            BootstrapError::ConfigValidation { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn hector_intent_file_requires_strict_0400_or_0600_confined_regular_file() {
        let dir = local_test_dir("aifm-hector-intent-modes").unwrap();
        let intent_path = dir.path().join("intent.txt");
        std::fs::write(&intent_path, b"pair-intent-canary-01\n").unwrap();

        for ok_mode in [0o400, 0o600] {
            std::fs::set_permissions(&intent_path, PermissionsExt::from_mode(ok_mode)).unwrap();
            let parsed = read_hector_intent_file(&intent_path).unwrap();
            assert_eq!(parsed.as_str(), "pair-intent-canary-01");
        }

        for bad_mode in [0o644, 0o640, 0o440, 0o444, 0o700] {
            std::fs::set_permissions(&intent_path, PermissionsExt::from_mode(bad_mode)).unwrap();
            let err = read_hector_intent_file(&intent_path).unwrap_err();
            assert!(
                matches!(err, BootstrapError::ConfigValidation { .. }),
                "mode {bad_mode:04o} doit être refusé fail-closed, reçu {err:?}"
            );
            assert!(!format!("{err}").contains("pair-intent-canary-01"));
        }

        std::fs::set_permissions(&intent_path, PermissionsExt::from_mode(0o600)).unwrap();
        let link_path = dir.path().join("intent.link");
        std::os::unix::fs::symlink(&intent_path, &link_path).unwrap();
        assert!(read_hector_intent_file(&link_path).is_err());
    }

    #[test]
    fn run_observe_timeout_ms_bounds_and_projection_preserve_config() {
        let dir = local_test_dir("aifm-observe-timeout-bounds").unwrap();
        let mut cfg = sample_config(dir.path());
        cfg.run_observe_timeout_ms = Some(250);
        let unified = WorkerBootstrapConfig::V1(cfg.clone());
        assert_eq!(
            unified.run_observe_timeout(),
            Some(std::time::Duration::from_millis(250))
        );
        cfg.validate_and_load().expect("250ms within valid bounds");

        for invalid_ms in [
            0,
            MIN_RUN_OBSERVE_TIMEOUT_MS - 1,
            MAX_RUN_OBSERVE_TIMEOUT_MS + 1,
        ] {
            let mut bad = sample_config(dir.path());
            bad.run_observe_timeout_ms = Some(invalid_ms);
            assert!(matches!(
                bad.validate_and_load().unwrap_err(),
                BootstrapError::ConfigValidation { .. }
            ));
        }
    }
}
