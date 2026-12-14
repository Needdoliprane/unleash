// SPDX-License-Identifier: Apache-2.0
//! Appairage sortant exclusif `Hector Local Pro` (`ADR-25`, `HCT-098`).
//!
//! Implémente `unleash worker pair --hector-intent-file <path|->|--hector-intent-stdin --endpoint <https-url> --state-dir <dir>` :
//! - Client HTTPS **strictement sortant** vers `POST <endpoint>/v1/account/personal-workers/pairings/claim`
//!   (zéro socket d'écoute ouvert localement) ;
//! - Validation stricte de `<ref>`, de l'URL HTTPS (sans `userinfo`/query/fragment) et des chemins
//!   hors `.claude/` (`INV-046`) ;
//! - Rédaction complète de `pairing_ref` et des clés privées PEM dans `Debug`/`Display`/erreurs (`INV-052`) ;
//! - Persistance atomique `0600` (`O_NOFOLLOW`, refus des symlinks) imposant `allow_external = false`
//!   et `model_policy = local_only` (souveraineté locale garantie avant tout appel réseau ultérieur).

use std::fmt;
use std::fs::{self, DirBuilder};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::{Certificate, Client, Identity, StatusCode};
use serde::{Deserialize, Serialize};
use unleash_platform::{assert_not_under_claude, redact_url_for_audit, write_private_file_atomic};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::config::{
    MAX_PEM_FILE_BYTES, SCHEMA_BOOTSTRAP_CONFIG_V2, WorkerBootstrapConfigV2, check_not_claude_path,
    deserialize_uuid_strict, normalize_strict_https_origin, read_bounded_bytes_checked,
    serialize_uuid_canonical,
};
use crate::error::BootstrapError;
use crate::wire::{
    HEADER_RECEIPT_SHA256, MAX_MANIFEST_BYTES, MAX_REQUEST_BYTES, WorkerModelPolicy,
    decode_strict_bounded, deserialize_canonical_uuid, deserialize_non_blank_id,
    deserialize_positive_i64, encode_bounded_request_with_limit, is_python_whitespace,
    verify_sha256_header,
};
use crate::wire_v2::validate_strict_https_endpoint_url;

/// Chemin HTTP officiel de réclamation d'appairage `Hector Local Pro`.
pub const HECTOR_PAIRING_CLAIM_PATH: &str = "/v1/account/personal-workers/pairings/claim";

/// Version de schéma de la requête fermée sortante de réclamation d'appairage.
pub const SCHEMA_HECTOR_PAIRING_CLAIM_REQUEST_V1: &str = "aifm.hector-pairing-claim-request.v1";

/// Version de schéma de la réponse fermée d'appairage retournée par AIFM/Hector.
pub const SCHEMA_HECTOR_PAIRING_CLAIM_V1: &str = "aifm.hector-pairing-claim.v1";

/// Version de schéma de l'identité persistée en `0600` (`paired-identity.json`).
pub const SCHEMA_PAIRED_IDENTITY_V1: &str = "unleash.hector-paired-identity.v1";

/// Version de schéma de la configuration générée `Hector Local Pro` (`local-pro-config.json`).
pub const SCHEMA_LOCAL_PRO_CONFIG_V1: &str = "unleash.hector-local-pro-config.v1";

/// Version de schéma du résultat structuré retourné par [`run_worker_pair`].
pub const SCHEMA_WORKER_PAIR_OUTCOME_V1: &str = "unleash.worker-pair-outcome.v1";

const PAIRING_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const PAIRING_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Longueur maximale en octets d'une référence ou jeton court d'appairage Hector.
pub const MAX_PAIRING_REF_BYTES: usize = 256;

/// Jeton d'intention d'appairage Hector protégé par `Zeroizing` et masqué en `Debug`.
#[derive(Clone)]
pub struct RedactedPairingRef(Zeroizing<String>);

impl RedactedPairingRef {
    /// Valide et encapsule une référence d'appairage Hector (`1..=256` caractères ASCII `[!-~]`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] sans exposer la référence si elle est vide,
    /// trop longue ou contient des blancs/caractères de contrôle.
    pub fn parse(raw: &str) -> Result<Self, BootstrapError> {
        validate_pairing_ref(raw)?;
        Ok(Self(Zeroizing::new(raw.to_owned())))
    }

    /// Accès interne protégé pour l'encodage de la requête HTTPS sortante uniquement.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for RedactedPairingRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<REDACTED_PAIRING_REF>")
    }
}

/// Paramètres d'entrée de `unleash worker pair`.
#[derive(Debug, Clone)]
pub struct WorkerPairRequest {
    /// Référence ou jeton court d'appairage émis par Hector (`--hector-intent-file` / stdin).
    pub pairing_ref: RedactedPairingRef,
    /// URL HTTPS stricte du endpoint Hector / AIFM (`--endpoint`).
    pub endpoint_url: String,
    /// Répertoire d'état privé (`--state-dir`, strictement hors `.claude/`).
    pub state_dir: PathBuf,
    /// Chemin optionnel vers la CA racine PEM pour les tests mTLS/TLS privés (`--ca-pem`).
    pub server_ca_pem_path: Option<PathBuf>,
}

/// Requête fermée envoyée en `POST <endpoint>/v1/account/personal-workers/pairings/claim`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HectorPairingClaimRequest {
    /// Identifiant de contrat (`aifm.hector-pairing-claim-request.v1`).
    pub schema_version: String,
    /// Jeton/référence d'appairage (`^[!-~]{1,256}$`).
    #[serde(deserialize_with = "deserialize_pairing_ref")]
    pub pairing_ref: String,
}

impl fmt::Debug for HectorPairingClaimRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HectorPairingClaimRequest")
            .field("schema_version", &self.schema_version)
            .field("pairing_ref", &"<REDACTED_PAIRING_REF>")
            .finish()
    }
}

impl HectorPairingClaimRequest {
    /// Construit la requête fermée d'appairage à partir d'une référence validée.
    #[must_use]
    pub fn from_redacted(pairing_ref: &RedactedPairingRef) -> Self {
        Self {
            schema_version: String::from(SCHEMA_HECTOR_PAIRING_CLAIM_REQUEST_V1),
            pairing_ref: pairing_ref.as_str().to_owned(),
        }
    }
}

/// Réponse fermée retournée par `POST /v1/account/personal-workers/pairings/claim`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HectorPairingClaimResponse {
    /// Identifiant de contrat (`aifm.hector-pairing-claim.v1`).
    pub schema_version: String,
    /// Référence de compte liée (`1..=256`, non blanche).
    #[serde(deserialize_with = "deserialize_non_blank_id")]
    pub account_ref: String,
    /// UUID canonique du tenant.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub tenant_id: String,
    /// Génération active du worker personnel (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub generation: i64,
    /// Origine HTTPS stricte du service AIFM C12 cible pour les futurs pulls.
    pub base_url: String,
    /// UUID canonique de l'installation attribuée.
    #[serde(deserialize_with = "deserialize_canonical_uuid")]
    pub installation_id: String,
    /// Certificat client mTLS au format PEM.
    pub client_cert_pem: String,
    /// Clé privée client mTLS au format PEM (zéroïsé à la destruction logique ; masquée en `Debug`).
    pub client_key_pem: String,
    /// Certificat(s) CA serveur AIFM au format PEM.
    pub server_ca_pem: String,
    /// Échéance Unix en secondes de l'identité émise (`>= 1`).
    #[serde(deserialize_with = "deserialize_positive_i64")]
    pub expires_at: i64,
    /// Souveraineté stricte imposée (`false` obligatoire en mode `Hector Local Pro`).
    pub allow_external: bool,
}

impl fmt::Debug for HectorPairingClaimResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HectorPairingClaimResponse")
            .field("schema_version", &self.schema_version)
            .field("account_ref", &self.account_ref)
            .field("tenant_id", &self.tenant_id)
            .field("generation", &self.generation)
            .field("base_url", &redact_url_for_audit(&self.base_url))
            .field("installation_id", &self.installation_id)
            .field("client_cert_pem_len", &self.client_cert_pem.len())
            .field("client_key_pem", &"<REDACTED_PRIVATE_KEY>")
            .field("server_ca_pem_len", &self.server_ca_pem.len())
            .field("expires_at", &self.expires_at)
            .field("allow_external", &self.allow_external)
            .finish()
    }
}

/// Identité persistée dans `<state_dir>/paired-identity.json` (`0600`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairedWorkerIdentity {
    /// Identifiant de contrat (`unleash.hector-paired-identity.v1`).
    pub schema_version: String,
    /// Référence de compte liée.
    pub account_ref: String,
    /// UUID du tenant associé.
    #[serde(
        deserialize_with = "deserialize_uuid_strict",
        serialize_with = "serialize_uuid_canonical"
    )]
    pub tenant_id: Uuid,
    /// Génération de worker personnel attribuée (`>= 1`).
    pub generation: i64,
    /// Origine HTTPS normalisée du service AIFM C12.
    pub base_url: String,
    /// UUID de l'installation attribuée.
    #[serde(
        deserialize_with = "deserialize_uuid_strict",
        serialize_with = "serialize_uuid_canonical"
    )]
    pub installation_id: Uuid,
    /// Échéance Unix en secondes de l'identité émise.
    pub expires_at: i64,
    /// Drapeau de souveraineté imposé (`false`).
    pub allow_external: bool,
    /// Chemin du certificat CA serveur (`0600`).
    pub server_ca_pem_path: PathBuf,
    /// Chemin du certificat client mTLS (`0600`).
    pub client_cert_pem_path: PathBuf,
    /// Chemin de la clé privée client mTLS (`0600`, masqué en `Debug`).
    pub client_key_pem_path: PathBuf,
}

impl fmt::Debug for PairedWorkerIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairedWorkerIdentity")
            .field("schema_version", &self.schema_version)
            .field("account_ref", &self.account_ref)
            .field("tenant_id", &self.tenant_id)
            .field("generation", &self.generation)
            .field("base_url", &redact_url_for_audit(&self.base_url))
            .field("installation_id", &self.installation_id)
            .field("expires_at", &self.expires_at)
            .field("allow_external", &self.allow_external)
            .field("server_ca_pem_path", &self.server_ca_pem_path)
            .field("client_cert_pem_path", &self.client_cert_pem_path)
            .field("client_key_pem_path", &"<REDACTED_PATH>")
            .finish()
    }
}

/// Profil persisté dans `<state_dir>/local-pro-config.json` (`0600`, `allow_external=false`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairedLocalProConfig {
    /// Identifiant de contrat (`unleash.hector-local-pro-config.v1`).
    pub schema_version: String,
    /// Origine HTTPS normalisée du service AIFM C12.
    pub base_url: String,
    /// Liste blanche d'origines HTTPS autorisées.
    pub allowed_bootstrap_origins: Vec<String>,
    /// Chemin du certificat CA serveur (`0600`).
    pub server_ca_pem_path: PathBuf,
    /// Chemin du certificat client mTLS (`0600`).
    pub client_cert_pem_path: PathBuf,
    /// Chemin de la clé privée client mTLS (`0600`).
    pub client_key_pem_path: PathBuf,
    /// Référence de compte associée.
    pub account_ref: String,
    /// UUID du tenant associé.
    #[serde(
        deserialize_with = "deserialize_uuid_strict",
        serialize_with = "serialize_uuid_canonical"
    )]
    pub tenant_id: Uuid,
    /// UUID de l'installation attendue.
    #[serde(
        deserialize_with = "deserialize_uuid_strict",
        serialize_with = "serialize_uuid_canonical"
    )]
    pub expected_installation_id: Uuid,
    /// Génération attribuée (`>= 1`).
    pub generation: i64,
    /// Échéance Unix en secondes de l'identité.
    pub expires_at: i64,
    /// Répertoire de rendez-vous privé `0700` prévu pour `unleashd`.
    pub rendezvous_dir: PathBuf,
    /// Racine de données locale prévue pour `unleashd`.
    pub data_root: PathBuf,
    /// Souveraineté stricte : toujours `false` en profil `Hector Local Pro`.
    pub allow_external: bool,
    /// Politique modèle stricte : toujours `local_only`.
    pub model_policy: WorkerModelPolicy,
    /// Profil egress strict : `c12_only`.
    pub egress_profile: String,
}

impl fmt::Debug for PairedLocalProConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairedLocalProConfig")
            .field("schema_version", &self.schema_version)
            .field("base_url", &redact_url_for_audit(&self.base_url))
            .field("allowed_bootstrap_origins", &self.allowed_bootstrap_origins)
            .field("server_ca_pem_path", &self.server_ca_pem_path)
            .field("client_cert_pem_path", &self.client_cert_pem_path)
            .field("client_key_pem_path", &"<REDACTED_PATH>")
            .field("account_ref", &self.account_ref)
            .field("tenant_id", &self.tenant_id)
            .field("expected_installation_id", &self.expected_installation_id)
            .field("generation", &self.generation)
            .field("expires_at", &self.expires_at)
            .field("rendezvous_dir", &self.rendezvous_dir)
            .field("data_root", &self.data_root)
            .field("allow_external", &self.allow_external)
            .field("model_policy", &self.model_policy)
            .field("egress_profile", &self.egress_profile)
            .finish()
    }
}

impl PairedLocalProConfig {
    /// Relit et valide strictement un fichier `local-pro-config.json` en refusant toute altération
    /// de `allow_external == false` ou `model_policy == local_only`.
    ///
    /// # Errors
    /// Retourne [`BootstrapError`] si le fichier est sous `.claude/`, altéré ou incompatible avec la
    /// souveraineté `Hector Local Pro`.
    pub fn load_from_path(path: &Path) -> Result<Self, BootstrapError> {
        check_not_claude_path(path)?;
        let raw = crate::config::read_bounded_utf8_file(path, 64 * 1024, "read_local_pro_config")?;
        let parsed: Self = unleash_protocol::from_json_str_strict(&raw).map_err(|err| {
            BootstrapError::ConfigValidation {
                reason: format!("configuration local-pro-config.json invalide : {err}"),
            }
        })?;
        parsed.validate_sovereignty()?;
        Ok(parsed)
    }

    /// Lie ce profil appairé à une mission `(mission_id, attempt_id)` pour produire une
    /// [`WorkerBootstrapConfigV2`] souveraine (`allow_external: false`, `model_policy: local_only`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] si le profil a été altéré hors souveraineté.
    pub fn bind_mission(
        &self,
        mission_id: Uuid,
        attempt_id: Uuid,
        expected_policy_digest: String,
        expected_image_digest: String,
        unleash_revision: Option<String>,
        state_file_path: Option<PathBuf>,
    ) -> Result<WorkerBootstrapConfigV2, BootstrapError> {
        self.validate_sovereignty()?;
        Ok(WorkerBootstrapConfigV2 {
            schema_version: String::from(SCHEMA_BOOTSTRAP_CONFIG_V2),
            base_url: self.base_url.clone(),
            server_ca_pem_path: self.server_ca_pem_path.clone(),
            client_cert_pem_path: self.client_cert_pem_path.clone(),
            client_key_pem_path: self.client_key_pem_path.clone(),
            bearer_token_path: None,
            allowed_bootstrap_origins: self.allowed_bootstrap_origins.clone(),
            expected_installation_id: self.expected_installation_id,
            expected_policy_digest,
            expected_image_digest,
            unleash_revision,
            mission_id,
            attempt_id,
            rendezvous_dir: self.rendezvous_dir.clone(),
            data_root: self.data_root.clone(),
            state_file_path,
            min_free_bytes: None,
            run_observe_timeout_ms: None,
            allow_external: false,
            model_policy: Some(WorkerModelPolicy::LocalOnly),
            egress_profile: Some(self.egress_profile.clone()),
            tool_proxy_url: None,
            account_ref: Some(self.account_ref.clone()),
            tenant_id: Some(self.tenant_id),
            generation: Some(self.generation),
            pod_uid: None,
            checkpoint_digest: None,
            data_workspace_id: None,
            data_workspace_slug: None,
            allow_public_workspace_read: None,
            public_workspace_id: None,
        })
    }

    fn validate_sovereignty(&self) -> Result<(), BootstrapError> {
        if self.schema_version != SCHEMA_LOCAL_PRO_CONFIG_V1 {
            return Err(BootstrapError::ConfigValidation {
                reason: format!(
                    "schema_version '{0}' inattendu pour local-pro-config.json",
                    self.schema_version
                ),
            });
        }
        if self.allow_external {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "violation souveraineté Hector Local Pro : allow_external doit valoir false",
                ),
            });
        }
        if self.model_policy != WorkerModelPolicy::LocalOnly {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "violation souveraineté Hector Local Pro : model_policy doit valoir local_only",
                ),
            });
        }
        let _origin = normalize_strict_https_origin(&self.base_url, "base_url")?;
        Ok(())
    }
}

/// Résultat structuré retourné par `unleash worker pair` (aucun secret ni clé privée inclus).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingOutcome {
    /// Identifiant de contrat (`unleash.worker-pair-outcome.v1`).
    pub schema_version: String,
    /// Statut nominal (`"paired"`).
    pub status: String,
    /// Référence de compte liée.
    pub account_ref: String,
    /// UUID du tenant attribué.
    pub tenant_id: Uuid,
    /// UUID de l'installation attribuée.
    pub installation_id: Uuid,
    /// Génération de worker personnel attribuée (`>= 1`).
    pub generation: i64,
    /// Origine HTTPS normalisée du service AIFM C12.
    pub base_url: String,
    /// Échéance Unix en secondes de l'identité émise.
    pub expires_at: i64,
    /// Drapeau de souveraineté (`false` garanti).
    pub allow_external: bool,
    /// Politique modèle locale (`"local_only"`).
    pub model_policy: WorkerModelPolicy,
    /// Chemin du fichier `local-pro-config.json` (`0600`).
    pub config_path: PathBuf,
    /// Chemin du fichier `paired-identity.json` (`0600`).
    pub identity_path: PathBuf,
    /// Chemin du répertoire de rendez-vous privé (`0700`).
    pub rendezvous_dir: PathBuf,
    /// Chemin de la racine de données locale (`0700`).
    pub data_root: PathBuf,
    /// Confirme qu'aucun port d'écoute local n'a été ouvert (`0`).
    pub listening_ports_opened: u8,
}

/// Valide strictement la syntaxe d'une référence ou jeton d'appairage Hector (`1..=256` ASCII `[!-~]`).
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] sans exposer le secret en cas de format invalide.
pub fn validate_pairing_ref(raw: &str) -> Result<(), BootstrapError> {
    if raw.is_empty()
        || raw.len() > MAX_PAIRING_REF_BYTES
        || !raw.bytes().all(|b| matches!(b, 0x21..=0x7e))
    {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "référence d'appairage Hector invalide (attendu 1..={MAX_PAIRING_REF_BYTES} octets ASCII [!-~] sans espace ni contrôle)"
            ),
        });
    }
    Ok(())
}

/// Valide des octets bruts lus depuis un fichier confiné (`0600`/`0400`) ou `stdin`
/// en supprimant uniquement un saut de ligne terminal (`\r`/`\n`), puis encapsule
/// le jeton dans [`RedactedPairingRef`] sans exposer sa valeur en cas d'erreur.
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] si les octets ne sont pas UTF-8 ou
/// violent la syntaxe stricte [`validate_pairing_ref`].
pub fn parse_hector_intent_bytes(raw_bytes: &[u8]) -> Result<RedactedPairingRef, BootstrapError> {
    let raw_str = std::str::from_utf8(raw_bytes).map_err(|_| BootstrapError::ConfigValidation {
        reason: String::from("référence d'appairage Hector non UTF-8"),
    })?;
    let trimmed = raw_str.trim_end_matches(['\r', '\n']);
    RedactedPairingRef::parse(trimmed)
}

/// Lit et valide de façon bornée la référence ou le jeton d'appairage Hector sur `stdin`
/// sans jamais l'exposer dans les arguments de ligne de commande (`ps` / `/proc/<pid>/cmdline`).
///
/// # Errors
/// Retourne [`BootstrapError::Io`] ou [`BootstrapError::ConfigValidation`] si la lecture échoue,
/// dépasse [`MAX_PAIRING_REF_BYTES`] ou viole la syntaxe stricte [`validate_pairing_ref`].
pub fn read_hector_intent_stdin() -> Result<RedactedPairingRef, BootstrapError> {
    use std::io::Read as _;

    let max_read = u64::try_from(MAX_PAIRING_REF_BYTES.saturating_add(5)).unwrap_or(u64::MAX);
    let mut raw = Zeroizing::new(Vec::new());
    std::io::stdin()
        .take(max_read)
        .read_to_end(&mut raw)
        .map_err(|err| BootstrapError::Io {
            operation: "read_hector_intent_stdin",
            path: String::from("<stdin>"),
            source: err,
        })?;
    if raw.len() > MAX_PAIRING_REF_BYTES.saturating_add(4) {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "référence d'appairage stdin trop volumineuse (max {MAX_PAIRING_REF_BYTES} octets)"
            ),
        });
    }
    parse_hector_intent_bytes(&raw)
}

/// Exécute l'appairage sortant exclusif `Hector Local Pro` (`ADR-25`) sans ouvrir aucun socket
/// d'écoute et persiste l'identité + configuration locale en permissions `0600`.
///
/// # Errors
/// Retourne [`BootstrapError`] si `<ref>`, `--endpoint`, `--state-dir` (dont `.claude/` ou lien
/// symbolique) ou le matériel PEM retourné est invalide, expiré ou tente `allow_external=true`.
pub async fn run_worker_pair(
    request: &WorkerPairRequest,
    clock_now_secs: impl Fn() -> i64,
) -> Result<PairingOutcome, BootstrapError> {
    validate_pairing_ref(request.pairing_ref.as_str())?;
    check_not_claude_path(&request.state_dir)?;
    if let Some(ref ca_path) = request.server_ca_pem_path {
        check_not_claude_path(ca_path)?;
    }
    let normalized_endpoint =
        validate_strict_https_endpoint_url(&request.endpoint_url, "endpoint")?;
    let claim_url = format!(
        "{}{}",
        normalized_endpoint.trim_end_matches('/'),
        HECTOR_PAIRING_CLAIM_PATH
    );
    let audit_endpoint = redact_url_for_audit(&normalized_endpoint);

    prepare_private_pairing_dir(&request.state_dir)?;
    let rendezvous_dir = request.state_dir.join("rendezvous");
    let data_root = request.state_dir.join("data");
    prepare_private_pairing_dir(&rendezvous_dir)?;
    prepare_private_pairing_dir(&data_root)?;

    let client = build_outbound_pairing_client(request.server_ca_pem_path.as_deref())?;
    let claim =
        exchange_pairing_claim(&client, &claim_url, &audit_endpoint, &request.pairing_ref).await?;
    let verified = validate_pairing_claim_response(&claim, &clock_now_secs)?;

    persist_paired_state_files(
        &request.state_dir,
        rendezvous_dir,
        data_root,
        claim,
        verified,
    )
}

async fn exchange_pairing_claim(
    client: &Client,
    claim_url: &str,
    audit_endpoint: &str,
    pairing_ref: &RedactedPairingRef,
) -> Result<HectorPairingClaimResponse, BootstrapError> {
    let claim_req = HectorPairingClaimRequest::from_redacted(pairing_ref);
    let body_bytes = encode_bounded_request_with_limit(&claim_req, MAX_REQUEST_BYTES)?;
    let content_len = body_bytes.len();

    let mut response = client
        .post(claim_url)
        .header(CONTENT_TYPE, "application/json")
        .header(CONTENT_LENGTH, content_len)
        .body(body_bytes)
        .send()
        .await
        .map_err(|err| BootstrapError::HttpTransport {
            operation: "pair/claim",
            timed_out: err.is_timeout(),
            reason: format!(
                "échec d'appel HTTPS sortant vers {audit_endpoint} ({})",
                if err.is_connect() {
                    "connexion impossible"
                } else {
                    "réseau/expiration"
                }
            ),
        })?;

    let status = response.status();
    if status != StatusCode::OK {
        return Err(BootstrapError::AifmRejected {
            status: status.as_u16(),
            code: format!("HTTP_{}", status.as_u16()),
            retryable: status == StatusCode::SERVICE_UNAVAILABLE,
            retry_after_secs: None,
        });
    }
    let headers = response.headers().clone();
    let raw_bytes = crate::client::read_bounded_response(
        &mut response,
        MAX_MANIFEST_BYTES,
        "pair/claim",
        false,
        audit_endpoint,
    )
    .await?;

    let mut receipt_headers = Vec::new();
    for val in headers.get_all(HEADER_RECEIPT_SHA256) {
        let text = val
            .to_str()
            .map_err(|_| BootstrapError::IntegrityViolation {
                reason: String::from("en-tête X-AIFM-Receipt-SHA256 non ASCII sur appairage"),
            })?;
        receipt_headers.push(text);
    }
    if !receipt_headers.is_empty() {
        verify_sha256_header(HEADER_RECEIPT_SHA256, &receipt_headers, &raw_bytes)?;
    }

    decode_strict_bounded(&raw_bytes, MAX_MANIFEST_BYTES, "hector-pairing-claim")
}

fn persist_paired_state_files(
    state_dir: &Path,
    rendezvous_dir: PathBuf,
    data_root: PathBuf,
    claim: HectorPairingClaimResponse,
    verified: VerifiedPairingClaim,
) -> Result<PairingOutcome, BootstrapError> {
    // CDX-UNL-030 : isoler le matériel PEM par génération sous `generations/gen-<generation>/`
    // avant de basculer atomiquement `paired-identity.json` et `local-pro-config.json`.
    // Ainsi, une coupure en cours de ré-appairage laisse intacte et lisible la génération précédente.
    let generations_root = state_dir.join("generations");
    prepare_private_pairing_dir(&generations_root)?;
    let gen_dir = generations_root.join(format!("gen-{}", claim.generation));
    prepare_private_pairing_dir(&gen_dir)?;

    let ca_path = gen_dir.join("server-ca.pem");
    let cert_path = gen_dir.join("client-cert.pem");
    let key_path = gen_dir.join("client-key.pem");
    let identity_path = state_dir.join("paired-identity.json");
    let config_path = state_dir.join("local-pro-config.json");

    let key_pem_zeroized = Zeroizing::new(claim.client_key_pem.as_bytes().to_vec());
    write_private_file_atomic(&ca_path, claim.server_ca_pem.as_bytes())?;
    write_private_file_atomic(&cert_path, claim.client_cert_pem.as_bytes())?;
    write_private_file_atomic(&key_path, &key_pem_zeroized)?;

    let identity = PairedWorkerIdentity {
        schema_version: String::from(SCHEMA_PAIRED_IDENTITY_V1),
        account_ref: claim.account_ref.clone(),
        tenant_id: verified.tenant_id,
        generation: claim.generation,
        base_url: verified.base_origin.clone(),
        installation_id: verified.installation_id,
        expires_at: claim.expires_at,
        allow_external: false,
        server_ca_pem_path: ca_path.clone(),
        client_cert_pem_path: cert_path.clone(),
        client_key_pem_path: key_path.clone(),
    };
    let identity_json =
        serde_json::to_vec_pretty(&identity).map_err(|err| BootstrapError::StatePersistence {
            path: identity_path.display().to_string(),
            reason: format!("sérialisation paired-identity.json impossible : {err}"),
        })?;
    write_private_file_atomic(&identity_path, &identity_json)?;

    let local_pro_cfg = PairedLocalProConfig {
        schema_version: String::from(SCHEMA_LOCAL_PRO_CONFIG_V1),
        base_url: verified.base_origin.clone(),
        allowed_bootstrap_origins: vec![verified.base_origin.clone()],
        server_ca_pem_path: ca_path,
        client_cert_pem_path: cert_path,
        client_key_pem_path: key_path,
        account_ref: claim.account_ref.clone(),
        tenant_id: verified.tenant_id,
        expected_installation_id: verified.installation_id,
        generation: claim.generation,
        expires_at: claim.expires_at,
        rendezvous_dir: rendezvous_dir.clone(),
        data_root: data_root.clone(),
        allow_external: false,
        model_policy: WorkerModelPolicy::LocalOnly,
        egress_profile: String::from("c12_only"),
    };
    let config_json = serde_json::to_vec_pretty(&local_pro_cfg).map_err(|err| {
        BootstrapError::StatePersistence {
            path: config_path.display().to_string(),
            reason: format!("sérialisation local-pro-config.json impossible : {err}"),
        }
    })?;
    write_private_file_atomic(&config_path, &config_json)?;

    Ok(PairingOutcome {
        schema_version: String::from(SCHEMA_WORKER_PAIR_OUTCOME_V1),
        status: String::from("paired"),
        account_ref: claim.account_ref,
        tenant_id: verified.tenant_id,
        installation_id: verified.installation_id,
        generation: claim.generation,
        base_url: verified.base_origin,
        expires_at: claim.expires_at,
        allow_external: false,
        model_policy: WorkerModelPolicy::LocalOnly,
        config_path,
        identity_path,
        rendezvous_dir,
        data_root,
        listening_ports_opened: 0,
    })
}

struct VerifiedPairingClaim {
    tenant_id: Uuid,
    installation_id: Uuid,
    base_origin: String,
}

fn validate_pairing_claim_response(
    claim: &HectorPairingClaimResponse,
    clock_now_secs: &impl Fn() -> i64,
) -> Result<VerifiedPairingClaim, BootstrapError> {
    if claim.schema_version != SCHEMA_HECTOR_PAIRING_CLAIM_V1 {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "schema_version pairing-claim inattendu '{}' (attendu '{SCHEMA_HECTOR_PAIRING_CLAIM_V1}')",
                claim.schema_version
            ),
        });
    }
    if claim.allow_external {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from(
                "violation souveraineté Hector Local Pro : allow_external=true refusé dans pairing-claim",
            ),
        });
    }
    let now = clock_now_secs();
    if now <= 0 {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("horloge locale invalide ({now} <= 0)"),
        });
    }
    if claim.expires_at <= now {
        return Err(BootstrapError::AifmRejected {
            status: 403,
            code: String::from("PAIRING_EXPIRED"),
            retryable: false,
            retry_after_secs: None,
        });
    }
    let base_origin = normalize_strict_https_origin(&claim.base_url, "base_url")?;
    let tenant_id = crate::wire_v2::require_canonical_uuid(&claim.tenant_id, "tenant_id")?;
    let installation_id =
        crate::wire_v2::require_canonical_uuid(&claim.installation_id, "installation_id")?;

    validate_pem_material(
        &claim.server_ca_pem,
        &claim.client_cert_pem,
        &claim.client_key_pem,
    )?;

    Ok(VerifiedPairingClaim {
        tenant_id,
        installation_id,
        base_origin,
    })
}

fn validate_pem_material(
    server_ca_pem: &str,
    client_cert_pem: &str,
    client_key_pem: &str,
) -> Result<(), BootstrapError> {
    if server_ca_pem.len() < 32
        || server_ca_pem.len() > MAX_PEM_FILE_BYTES
        || client_cert_pem.len() < 32
        || client_cert_pem.len() > MAX_PEM_FILE_BYTES
        || client_key_pem.len() < 32
        || client_key_pem.len() > MAX_PEM_FILE_BYTES
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("matériel PEM d'appairage hors bornes (32..=1 MiB)"),
        });
    }
    let ca_certs = Certificate::from_pem_bundle(server_ca_pem.as_bytes()).map_err(|err| {
        BootstrapError::IntegrityViolation {
            reason: format!("server_ca_pem invalide dans pairing-claim : {err}"),
        }
    })?;
    if ca_certs.is_empty() {
        return Err(BootstrapError::IntegrityViolation {
            reason: String::from("server_ca_pem vide dans pairing-claim"),
        });
    }
    let mut combined = Zeroizing::new(Vec::with_capacity(
        client_cert_pem.len() + client_key_pem.len() + 2,
    ));
    combined.extend_from_slice(client_cert_pem.as_bytes());
    if !client_cert_pem.ends_with('\n') {
        combined.push(b'\n');
    }
    combined.extend_from_slice(client_key_pem.as_bytes());
    if !client_key_pem.ends_with('\n') {
        combined.push(b'\n');
    }
    let _identity =
        Identity::from_pem(&combined).map_err(|_| BootstrapError::IntegrityViolation {
            reason: String::from(
                "client_cert_pem / client_key_pem mTLS invalide dans pairing-claim",
            ),
        })?;
    Ok(())
}

fn build_outbound_pairing_client(ca_pem_path: Option<&Path>) -> Result<Client, BootstrapError> {
    let mut builder = Client::builder()
        .tls_backend_rustls()
        .https_only(true)
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .dns_resolver(Arc::new(crate::client::AifmBootstrapDnsResolver))
        .connect_timeout(PAIRING_CONNECT_TIMEOUT)
        .timeout(PAIRING_REQUEST_TIMEOUT);

    if let Some(path) = ca_pem_path {
        let ca_bytes = read_bounded_bytes_checked(path, MAX_PEM_FILE_BYTES, "read_pairing_ca_pem")?;
        let certs = Certificate::from_pem_bundle(&ca_bytes).map_err(|err| {
            BootstrapError::TlsConfiguration {
                reason: format!("certificat --ca-pem invalide : {err}"),
            }
        })?;
        if certs.is_empty() {
            return Err(BootstrapError::TlsConfiguration {
                reason: String::from("--ca-pem ne contient aucun certificat CA"),
            });
        }
        builder = builder.tls_certs_only(certs);
    }

    builder
        .build()
        .map_err(|err| BootstrapError::TlsConfiguration {
            reason: format!("construction client HTTPS sortant appairage échouée : {err}"),
        })
}

#[cfg(unix)]
fn prepare_private_pairing_dir(dir: &Path) -> Result<(), BootstrapError> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};

    assert_not_under_claude(dir)?;
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(BootstrapError::StatePersistence {
                    path: dir.display().to_string(),
                    reason: String::from(
                        "--state-dir et ses sous-répertoires doivent être des répertoires réels (symlinks interdits)",
                    ),
                });
            }
            let expected_uid = unleash_platform::effective_uid();
            if meta.uid() != expected_uid {
                return Err(BootstrapError::StatePersistence {
                    path: dir.display().to_string(),
                    reason: format!(
                        "propriétaire répertoire d'état invalide (UID {} != {expected_uid})",
                        meta.uid()
                    ),
                });
            }
            if (meta.permissions().mode() & 0o077) != 0 {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|err| {
                    BootstrapError::StatePersistence {
                        path: dir.display().to_string(),
                        reason: format!("application chmod 0700 impossible : {err}"),
                    }
                })?;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent()
                && !parent.as_os_str().is_empty()
                && !parent.exists()
            {
                prepare_private_pairing_dir(parent)?;
            }
            DirBuilder::new()
                .mode(0o700)
                .create(dir)
                .map_err(|create_err| BootstrapError::StatePersistence {
                    path: dir.display().to_string(),
                    reason: format!("création répertoire privé 0700 impossible : {create_err}"),
                })?;
        }
        Err(err) => {
            return Err(BootstrapError::Io {
                operation: "stat_pairing_dir",
                path: dir.display().to_string(),
                source: err,
            });
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn prepare_private_pairing_dir(dir: &Path) -> Result<(), BootstrapError> {
    assert_not_under_claude(dir)?;
    Err(BootstrapError::StatePersistence {
        path: dir.display().to_string(),
        reason: String::from("persistance POSIX 0700/0600 non prise en charge hors Unix"),
    })
}

fn deserialize_pairing_ref<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    validate_pairing_ref(&raw).map_err(|err| {
        if raw.chars().all(is_python_whitespace) {
            serde::de::Error::custom("pairing_ref vide interdit")
        } else {
            serde::de::Error::custom(err.to_string())
        }
    })?;
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use unleash_testkit::local_test_dir;

    #[test]
    fn pairing_ref_validation_and_redacted_debug_hide_secrets() {
        assert!(RedactedPairingRef::parse("pair-intent-valid_01").is_ok());
        for bad in ["", "has space", "ctrl\nline", "tab\there", "émoji"] {
            let err = RedactedPairingRef::parse(bad).unwrap_err();
            assert!(!format!("{err}").contains("pair-intent"));
        }

        let r = RedactedPairingRef::parse("super-secret-intent-token-xyz").unwrap();
        let dbg = format!("{r:?}");
        assert!(!dbg.contains("super-secret-intent-token-xyz"));
        assert_eq!(dbg, "<REDACTED_PAIRING_REF>");

        let req = HectorPairingClaimRequest::from_redacted(&r);
        let req_dbg = format!("{req:?}");
        assert!(!req_dbg.contains("super-secret-intent-token-xyz"));

        let resp = HectorPairingClaimResponse {
            schema_version: String::from(SCHEMA_HECTOR_PAIRING_CLAIM_V1),
            account_ref: String::from("acct-42"),
            tenant_id: Uuid::from_u128(0x11).hyphenated().to_string(),
            generation: 1,
            base_url: String::from("https://127.0.0.1:8443"),
            installation_id: Uuid::from_u128(0x22).hyphenated().to_string(),
            client_cert_pem: "cert-placeholder".repeat(4),
            client_key_pem: String::from(
                "-----BEGIN PRIVATE KEY-----\nTOPSECRET-PEM\n-----END PRIVATE KEY-----",
            ),
            server_ca_pem: "ca-placeholder".repeat(4),
            expires_at: 2_000_000_000,
            allow_external: false,
        };
        let resp_dbg = format!("{resp:?}");
        assert!(!resp_dbg.contains("TOPSECRET-PEM"));
        assert!(resp_dbg.contains("<REDACTED_PRIVATE_KEY>"));
    }

    #[test]
    fn paired_local_pro_config_rejects_tampered_allow_external_or_cloud_policy() {
        let dir = local_test_dir("aifm-pair-sovereignty").unwrap();
        let cfg_path = dir.path().join("local-pro-config.json");
        let cfg = PairedLocalProConfig {
            schema_version: String::from(SCHEMA_LOCAL_PRO_CONFIG_V1),
            base_url: String::from("https://127.0.0.1:8443"),
            allowed_bootstrap_origins: vec![String::from("https://127.0.0.1:8443")],
            server_ca_pem_path: dir.path().join("server-ca.pem"),
            client_cert_pem_path: dir.path().join("client-cert.pem"),
            client_key_pem_path: dir.path().join("client-key.pem"),
            account_ref: String::from("acct-1"),
            tenant_id: Uuid::from_u128(0x10),
            expected_installation_id: Uuid::from_u128(0x20),
            generation: 1,
            expires_at: 2_000_000_000,
            rendezvous_dir: dir.path().join("rendezvous"),
            data_root: dir.path().join("data"),
            allow_external: false,
            model_policy: WorkerModelPolicy::LocalOnly,
            egress_profile: String::from("c12_only"),
        };

        std::fs::write(&cfg_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
        let loaded = PairedLocalProConfig::load_from_path(&cfg_path).unwrap();
        let bound = loaded
            .bind_mission(
                Uuid::from_u128(0x30),
                Uuid::from_u128(0x40),
                format!("sha256:{}", "a".repeat(64)),
                format!("sha256:{}", "b".repeat(64)),
                Some("c".repeat(40)),
                Some(dir.path().join("state.json")),
            )
            .unwrap();
        assert!(!bound.allow_external);
        assert_eq!(bound.model_policy, Some(WorkerModelPolicy::LocalOnly));

        let mut tampered_ext = cfg.clone();
        tampered_ext.allow_external = true;
        std::fs::write(&cfg_path, serde_json::to_vec_pretty(&tampered_ext).unwrap()).unwrap();
        assert!(PairedLocalProConfig::load_from_path(&cfg_path).is_err());

        let mut tampered_policy = cfg;
        tampered_policy.model_policy = WorkerModelPolicy::AllowedBounded;
        std::fs::write(
            &cfg_path,
            serde_json::to_vec_pretty(&tampered_policy).unwrap(),
        )
        .unwrap();
        assert!(PairedLocalProConfig::load_from_path(&cfg_path).is_err());
    }
}
