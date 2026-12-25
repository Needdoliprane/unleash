// SPDX-License-Identifier: Apache-2.0
//! Mode d'exécution Zero-Config `unleash worker persistent-ui` (`Mandat 42` /
//! `aifm.persistent-workspace.v1`).
//!
//! Orchestre proprement `unleashd` + `unleash-web` dans un conteneur/Pod confiné par `ai-guard`
//! (`UID/GID 1000:1000`, `readOnlyRootFilesystem: true`, `/workspace` monté en volume persistant) :
//! 1. Contrôle pré-vol Zero-Secret (aucune clé API LLM/OAuth dans l'environnement) et validation
//!    stricte `UNLEASH_GUARD_MODE=required_fail_closed` (jamais `GuardOptional` ni `BrokerOnly`).
//! 2. Initialise ou rouvre `/workspace/.unleash-state` (`0700`) et lance `unleashd` avec
//!    `--verify-integrity-on-boot` (`PRAGMA integrity_check` fail-closed), un socket Unix `0600`
//!    dans `/tmp` (zéro écriture hors `/workspace` et `/tmp`) et `--pinned-guard-endpoint`
//!    (`UNLEASH_GUARD_URL`) : le daemon refuse ensuite toute autre configuration Guard.
//! 3. Configure de manière idempotente via IPC (`UnleashClient`) :
//!    - `ConfigureGuard` (`guard_required`, `unleash.guard_mapping.approval_v1`),
//!    - `SetProviderProfile` (`aifm_relay` Zero-Secret vers `UNLEASH_C14_RELAY_URL` / `UNLEASH_MODEL_PROFILE`).
//! 4. Démarre `unleash-web` en mode `AuthMode::PersistentConfinedUi` sur le port interne
//!    `UNLEASH_WEB_PORT` avec le préfixe `UNLEASH_WEB_BASE_PATH`.
//! 5. Sur `SIGTERM` / `SIGINT` (mise en veille `pause`), ferme `unleash-web`, arrête proprement
//!    `unleashd` (`StopDaemon` → checkpoint WAL `SQLite` + arrêt enfants/terminaux), nettoie le
//!    socket éphémère et quitte en `< 3 s` avec le code `0`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use clap::Args;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::{Child, Command};
use unleash_client::{ClientConfig, UnleashClient};
use unleash_domain::{CommandId, RequestId, Revision};
use unleash_platform::{
    FilesystemQualifier, OsFilesystemQualifier, assert_not_under_claude,
    ensure_private_rendezvous_dir, qualify_local_filesystem_with,
};
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, QueryEnvelope};
use unleash_web::{
    AuthMode, PersistentConfinedUiConfig, WebAuthConfig, WebConfig, WebServer, WebServerOptions,
    validate_https_return_url, validate_web_base_path,
};
use uuid::Uuid;

use crate::CliError;

/// Mode d'exécution canonique détecté par `UNLEASH_MODE`.
pub const UNLEASH_MODE_PERSISTENT_CONFINED_UI: &str = "persistent_confined_ui";

/// Politique `GuardPort` obligatoire pour un worker persistant confiné (`ai-guard`).
const REQUIRED_GUARD_MODE: &str = "required_fail_closed";

/// Profil de mapping `GuardPort v1.1` (`approval_v1`).
const APPROVAL_V1_MAPPING_PROFILE: &str = "unleash.guard_mapping.approval_v1";

/// Port interne par défaut aligné sur `ai-guard::aifm::persistent_workspaces::DEFAULT_UNLEASH_WEB_PORT`.
const DEFAULT_PERSISTENT_UI_PORT: u16 = 3000;

/// Racine d'état persistante par défaut dans le volume `/workspace`.
const DEFAULT_PERSISTENT_STATE_DIR: &str = "/workspace/.unleash-state";

/// Chemin par défaut de la clé HMAC `ai-guard` montée en lecture seule (`0400`).
const DEFAULT_PROXY_AUTH_KEY_FILE: &str = "/run/secrets/ui-proxy-hmac.key";

/// Répertoire par défaut des assets Web compilés dans l'image OCI.
const DEFAULT_OCI_DIST_DIR: &str = "/usr/share/unleash-web/dist";

/// Répertoire par défaut des certificats mTLS injectés par `ai-guard` (K8s ou Docker).
const DEFAULT_MTLS_DIRS: &[&str] = &["/run/secrets/mtls", "/run/secrets/guardport"];

/// Variables d'environnement secrètes strictement interdites en mode Zero-Secret.
const FORBIDDEN_SECRET_ENV_NAMES: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "MISTRAL_API_KEY",
    "OPENROUTER_API_KEY",
    "AZURE_OPENAI_API_KEY",
    "UNLEASH_DEV_OPENAI_API_KEY",
    "UNLEASH_DEV_ANTHROPIC_API_KEY",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "GH_TOKEN",
    "GITHUB_TOKEN",
];

/// Options CLI optionnelles de `unleash worker persistent-ui` (surchargent les variables d'environnement).
#[derive(Debug, Clone, Default, Args)]
pub struct WorkerPersistentUiArgs {
    /// Surcharge `UNLEASH_STATE_DIR` (défaut : `/workspace/.unleash-state`).
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
    /// Surcharge l'interface d'écoute TCP d'`unleash-web` (défaut : `0.0.0.0`).
    #[arg(long)]
    pub listen_host: Option<IpAddr>,
    /// Surcharge `UNLEASH_WEB_PORT` (défaut : `3000`).
    #[arg(long)]
    pub port: Option<u16>,
    /// Surcharge `UNLEASH_WEB_BASE_PATH` (ex. `/ui-proxy/workspaces/<uuid>`).
    #[arg(long)]
    pub base_path: Option<String>,
    /// Surcharge le répertoire d'assets statiques compilés (`apps/gui-renderer/dist`).
    #[arg(long)]
    pub dist_dir: Option<PathBuf>,
    /// Surcharge le chemin du binaire `unleashd` (défaut : binaire frère de `unleash`).
    #[arg(long)]
    pub daemon_bin: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct PersistentUiRuntimeConfig {
    state_dir: PathBuf,
    listen_addr: SocketAddr,
    base_path: Option<String>,
    dist_dir: Option<PathBuf>,
    daemon_bin: PathBuf,
    guard_url: String,
    allow_loopback_http_guard: bool,
    c14_relay_url: String,
    model_profile_id: String,
    return_url: Option<String>,
    workspace_id: Uuid,
    tenant_id: Uuid,
    owner_principal_id: String,
    workspace_label: Option<String>,
    data_workspace_id: Option<Uuid>,
    data_workspace_slug: Option<String>,
    data_workspace_label: Option<String>,
    allow_public_workspace_read: bool,
    proxy_auth_key_file: PathBuf,
    mtls_dir: Option<PathBuf>,
}

/// Vérifie que l'environnement du processus ne contient aucune clé API LLM/OAuth (`Zero-Secret`).
///
/// # Errors
/// Retourne [`CliError::InvalidArgument`] si une variable secrète interdite est détectée.
pub fn enforce_zero_secret_env<I, K, V>(vars: I) -> Result<(), CliError>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    for (key, value) in vars {
        let name = key.as_ref();
        if value.as_ref().trim().is_empty() {
            continue;
        }
        let upper = name.to_ascii_uppercase();
        let forbidden = FORBIDDEN_SECRET_ENV_NAMES.contains(&upper.as_str())
            || upper.ends_with("_API_KEY")
            || upper.ends_with("_API_TOKEN")
            || upper.ends_with("_OAUTH_TOKEN");
        if forbidden {
            return Err(CliError::InvalidArgument(format!(
                "violation Zero-Secret : variable secrète interdite détectée dans l'environnement ({name})"
            )));
        }
    }
    Ok(())
}

/// Indique si le processus a été lancé avec `UNLEASH_MODE=persistent_confined_ui`.
#[must_use]
pub fn is_persistent_confined_ui_env_enabled() -> bool {
    std::env::var("UNLEASH_MODE")
        .ok()
        .is_some_and(|v| v.trim() == UNLEASH_MODE_PERSISTENT_CONFINED_UI)
}

/// Exécute la supervision complète `unleash worker persistent-ui` jusqu'à `SIGTERM`/`SIGINT`.
///
/// # Errors
/// Retourne [`CliError`] si le pré-vol Zero-Secret/GuardPort échoue, si `unleashd` refuse la base
/// corrompue ou ne démarre pas, ou si `unleash-web` échoue au bind.
#[expect(
    clippy::too_many_lines,
    reason = "Cycle de vie supervisé unique (pré-vol Zero-Secret, boot unleashd, bootstrap IPC Guard/C14, unleash-web, arrêt gracieux SIGTERM < 3 s)"
)]
pub async fn run_persistent_ui(
    args: &WorkerPersistentUiArgs,
    timeout: Duration,
) -> Result<Value, CliError> {
    enforce_zero_secret_env(std::env::vars())?;
    let cfg = resolve_runtime_config(args)?;
    let data_dir = prepare_confined_state_dirs(&cfg.state_dir)?;
    let storage_plan = resolve_confined_storage_plan(&cfg.state_dir, &data_dir)?;
    if let Err(err) = hydrate_confined_storage(&cfg, &storage_plan, timeout).await {
        storage_plan.cleanup_ephemeral();
        return Err(err);
    }

    let rdv_dir = match create_ephemeral_rdv_dir() {
        Ok(dir) => dir,
        Err(err) => {
            storage_plan.cleanup_ephemeral();
            return Err(err);
        }
    };
    let mut daemon_child = match spawn_confined_daemon(&cfg, &storage_plan, &rdv_dir) {
        Ok(child) => child,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&rdv_dir);
            storage_plan.cleanup_ephemeral();
            return Err(err);
        }
    };
    let socket_path = match wait_daemon_ready(&mut daemon_child, timeout).await {
        Ok(path) => path,
        Err(err) => {
            terminate_child_gracefully(&mut daemon_child).await;
            let _ = std::fs::remove_dir_all(&rdv_dir);
            storage_plan.cleanup_ephemeral();
            return Err(err);
        }
    };

    // Bootstrap idempotent GuardPort v1.1 (`guard_required`) + Relais LLM C14 via IPC réel.
    if let Err(err) = bootstrap_guard_and_c14(&socket_path, &cfg, timeout).await {
        stop_daemon_gracefully(&socket_path, &mut daemon_child).await;
        let _ = std::fs::remove_dir_all(&rdv_dir);
        storage_plan.cleanup_ephemeral();
        return Err(err);
    }

    // AUD-P5-UNLEASH-008 : épingle `public_origin` depuis `UNLEASH_WEB_PUBLIC_ORIGIN` (injecté
    // par AI-Guard `build_zero_secret_worker_env`) ou `UNLEASH_UI_PROXY_ORIGIN` /
    // `UNLEASH_PUBLIC_ORIGIN` ; sinon `security.rs` impose `Origin == X-Forwarded-Host / Host`.
    let confined_public_origin = std::env::var("UNLEASH_WEB_PUBLIC_ORIGIN")
        .ok()
        .or_else(|| std::env::var("UNLEASH_UI_PROXY_ORIGIN").ok())
        .or_else(|| std::env::var("UNLEASH_PUBLIC_ORIGIN").ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let web_cfg = WebConfig {
        listen_addr: cfg.listen_addr,
        public_origin: confined_public_origin,
        base_path: cfg.base_path.clone(),
        dist_dir: cfg.dist_dir.clone(),
        auth_mode: AuthMode::PersistentConfinedUi,
        allow_unauthenticated_remote: false,
        allow_insecure_http_remote: false,
        allow_web_secret_write_only: false,
        auth: WebAuthConfig {
            persistent_confined_ui: Some(PersistentConfinedUiConfig {
                workspace_id: cfg.workspace_id,
                tenant_id: cfg.tenant_id,
                owner_principal_id: cfg.owner_principal_id.clone(),
                proxy_auth_key_file: cfg.proxy_auth_key_file.clone(),
                workspace_label: cfg.workspace_label.clone(),
                return_url: cfg.return_url.clone(),
                model_profile_id: Some(cfg.model_profile_id.clone()),
                c14_relay_configured: true,
                allow_local_api_keys: false,
                max_clock_skew_secs: unleash_web::DEFAULT_AIGUARD_PROXY_MAX_CLOCK_SKEW_SECS,
                data_workspace_id: cfg.data_workspace_id,
                data_workspace_slug: cfg.data_workspace_slug.clone(),
                data_workspace_label: cfg.data_workspace_label.clone(),
                allow_public_workspace_read: cfg.allow_public_workspace_read,
            }),
            ..WebAuthConfig::default()
        },
        ..WebConfig::default()
    };
    let validated_web = match web_cfg.validate() {
        Ok(v) => v,
        Err(err) => {
            stop_daemon_gracefully(&socket_path, &mut daemon_child).await;
            let _ = std::fs::remove_dir_all(&rdv_dir);
            storage_plan.cleanup_ephemeral();
            return Err(CliError::Web(err));
        }
    };
    let web_client_cfg = ClientConfig::new(
        socket_path.clone(),
        ClientKind::Gui,
        env!("CARGO_PKG_VERSION"),
    )
    .with_timeouts(timeout, timeout);
    let server =
        match WebServer::bind_validated(validated_web, web_client_cfg, WebServerOptions::default())
            .await
        {
            Ok(srv) => srv,
            Err(err) => {
                stop_daemon_gracefully(&socket_path, &mut daemon_child).await;
                let _ = std::fs::remove_dir_all(&rdv_dir);
                storage_plan.cleanup_ephemeral();
                return Err(CliError::Web(err));
            }
        };

    let bound_addr = server.local_addr();
    log_persistent_ui_ready(bound_addr, &cfg);

    // Sert jusqu'à réception SIGTERM/SIGINT ou sortie prématurée d'`unleashd`.
    let mut daemon_exited_early = false;
    let serve_result = server
        .serve_until(async {
            tokio::select! {
                () = wait_shutdown_signal() => {}
                _ = daemon_child.wait() => {
                    daemon_exited_early = true;
                }
            }
        })
        .await;

    let shutdown_started = Instant::now();
    if !daemon_exited_early {
        stop_daemon_gracefully(&socket_path, &mut daemon_child).await;
    }
    let _ = std::fs::remove_dir_all(&rdv_dir);
    storage_plan.cleanup_ephemeral();
    let shutdown_ms = shutdown_started.elapsed().as_millis();
    tracing::info!(
        shutdown_ms = u64::try_from(shutdown_ms).unwrap_or(u64::MAX),
        daemon_exited_early,
        "persistent-ui.stopped"
    );

    serve_result?;
    if daemon_exited_early {
        return Err(CliError::InvalidArgument(String::from(
            "le daemon unleashd s'est arrêté de manière inattendue",
        )));
    }
    Ok(json!({
        "status": "stopped",
        "mode": UNLEASH_MODE_PERSISTENT_CONFINED_UI,
        "listen_addr": bound_addr.to_string(),
        "workspace_id": cfg.workspace_id.to_string(),
        "shutdown_ms": shutdown_ms,
    }))
}

#[expect(
    clippy::too_many_lines,
    reason = "Validation exhaustive des variables d'environnement du contrat aifm.persistent-workspace.v1"
)]
fn resolve_runtime_config(
    args: &WorkerPersistentUiArgs,
) -> Result<PersistentUiRuntimeConfig, CliError> {
    let guard_mode = read_env_trimmed("UNLEASH_GUARD_MODE").unwrap_or_default();
    if guard_mode != REQUIRED_GUARD_MODE {
        return Err(CliError::InvalidArgument(format!(
            "UNLEASH_GUARD_MODE doit valoir `{REQUIRED_GUARD_MODE}` en mode persistent_confined_ui (observé : `{guard_mode}`)"
        )));
    }

    let allow_loopback_http_guard =
        read_env_trimmed("UNLEASH_ALLOW_LOOPBACK_HTTP_GUARD").as_deref() == Some("1");
    let guard_url = read_required_env("UNLEASH_GUARD_URL")?;
    validate_endpoint_url(&guard_url, "UNLEASH_GUARD_URL", allow_loopback_http_guard)?;

    let c14_relay_url = read_required_env("UNLEASH_C14_RELAY_URL")?;
    validate_endpoint_url(&c14_relay_url, "UNLEASH_C14_RELAY_URL", false)?;

    let model_profile_id = read_required_env("UNLEASH_MODEL_PROFILE")?;
    if model_profile_id.len() > 128
        || model_profile_id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(CliError::InvalidArgument(String::from(
            "UNLEASH_MODEL_PROFILE invalide",
        )));
    }

    let workspace_id = parse_non_nil_uuid("AIGUARD_WORKSPACE_ID")?;
    let tenant_id = parse_non_nil_uuid("AIGUARD_TENANT_ID")?;
    let owner_principal_id = read_required_env("AIGUARD_OWNER_PRINCIPAL_ID")?;
    if owner_principal_id.len() > 128
        || owner_principal_id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(CliError::InvalidArgument(String::from(
            "AIGUARD_OWNER_PRINCIPAL_ID invalide",
        )));
    }

    let proxy_auth_key_file = read_env_trimmed("AIGUARD_PROXY_AUTH_KEY_FILE")
        .map_or_else(|| PathBuf::from(DEFAULT_PROXY_AUTH_KEY_FILE), PathBuf::from);
    assert_not_under_claude(&proxy_auth_key_file)?;

    let state_dir = args
        .state_dir
        .clone()
        .or_else(|| read_env_trimmed("UNLEASH_STATE_DIR").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_PERSISTENT_STATE_DIR));
    assert_not_under_claude(&state_dir)?;

    let port = match args.port {
        Some(p) => p,
        None => match read_env_trimmed("UNLEASH_WEB_PORT") {
            Some(raw) => raw.parse::<u16>().map_err(|_| {
                CliError::InvalidArgument(format!("UNLEASH_WEB_PORT invalide : `{raw}`"))
            })?,
            None => DEFAULT_PERSISTENT_UI_PORT,
        },
    };
    if port != 0 && port < 1024 {
        return Err(CliError::InvalidArgument(format!(
            "UNLEASH_WEB_PORT={port} doit être un port non privilégié (>= 1024)"
        )));
    }
    let listen_host = match args.listen_host {
        Some(ip) => ip,
        None => match read_env_trimmed("UNLEASH_WEB_LISTEN_HOST") {
            Some(raw) => raw.parse::<IpAddr>().map_err(|_| {
                CliError::InvalidArgument(format!("UNLEASH_WEB_LISTEN_HOST invalide : `{raw}`"))
            })?,
            None => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        },
    };
    let listen_addr = SocketAddr::new(listen_host, port);

    let raw_base_path = args
        .base_path
        .clone()
        .or_else(|| read_env_trimmed("UNLEASH_WEB_BASE_PATH"));
    let base_path = match raw_base_path {
        Some(raw) => Some(validate_web_base_path(&raw)?),
        None => None,
    };

    let return_url = match read_env_trimmed("UNLEASH_RETURN_URL") {
        Some(raw) => Some(validate_https_return_url(&raw)?),
        None => None,
    };
    let workspace_label = read_env_trimmed("AIGUARD_WORKSPACE_LABEL")
        .or_else(|| read_env_trimmed("UNLEASH_WORKSPACE_LABEL"));

    // Mandat 55 (ovpt.workspaces.v1) — zéro collision avec AIGUARD_WORKSPACE_ID (Atelier persistant) :
    // résolution optionnelle mais fail-closed en cas d'incohérence entre AIGUARD_DATA_WORKSPACE_ID et AIFM_DATA_WORKSPACE_ID.
    let guard_data_ws = parse_optional_non_nil_uuid("AIGUARD_DATA_WORKSPACE_ID")?;
    let aifm_data_ws = parse_optional_non_nil_uuid("AIFM_DATA_WORKSPACE_ID")?;
    if let (Some(g), Some(a)) = (guard_data_ws, aifm_data_ws)
        && g != a
    {
        return Err(CliError::InvalidArgument(format!(
            "incohérence workspace métier : AIGUARD_DATA_WORKSPACE_ID ({g}) != AIFM_DATA_WORKSPACE_ID ({a})"
        )));
    }
    let data_workspace_id = guard_data_ws.or(aifm_data_ws);
    let data_workspace_slug = read_env_trimmed("AIGUARD_DATA_WORKSPACE_SLUG")
        .or_else(|| read_env_trimmed("AIFM_DATA_WORKSPACE_SLUG"));
    let data_workspace_label = read_env_trimmed("AIGUARD_DATA_WORKSPACE_LABEL")
        .or_else(|| read_env_trimmed("AIFM_DATA_WORKSPACE_LABEL"));
    let allow_public_workspace_read = read_env_trimmed("AIGUARD_ALLOW_PUBLIC_WORKSPACE_READ")
        .or_else(|| read_env_trimmed("AIFM_ALLOW_PUBLIC_WORKSPACE_READ"))
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

    let dist_dir = args
        .dist_dir
        .clone()
        .or_else(|| read_env_trimmed("UNLEASH_WEB_DIST_DIR").map(PathBuf::from))
        .or_else(|| {
            let oci = PathBuf::from(DEFAULT_OCI_DIST_DIR);
            if oci.is_dir() {
                Some(oci)
            } else {
                let local = PathBuf::from("apps/gui-renderer/dist");
                local.is_dir().then_some(local)
            }
        });
    if let Some(ref d) = dist_dir {
        assert_not_under_claude(d)?;
    }

    let daemon_bin = match &args.daemon_bin {
        Some(bin) => bin.clone(),
        None => match read_env_trimmed("UNLEASH_DAEMON_BIN") {
            Some(raw) => PathBuf::from(raw),
            None => sibling_daemon_bin()?,
        },
    };

    let mtls_dir = read_env_trimmed("UNLEASH_MTLS_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            DEFAULT_MTLS_DIRS
                .iter()
                .map(PathBuf::from)
                .find(|p| p.is_dir())
        });

    Ok(PersistentUiRuntimeConfig {
        state_dir,
        listen_addr,
        base_path,
        dist_dir,
        daemon_bin,
        guard_url,
        allow_loopback_http_guard,
        c14_relay_url,
        model_profile_id,
        return_url,
        workspace_id,
        tenant_id,
        owner_principal_id,
        workspace_label,
        data_workspace_id,
        data_workspace_slug,
        data_workspace_label,
        allow_public_workspace_read,
        proxy_auth_key_file,
        mtls_dir,
    })
}

fn read_env_trimmed(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn read_required_env(name: &str) -> Result<String, CliError> {
    read_env_trimmed(name).ok_or_else(|| {
        CliError::InvalidArgument(format!(
            "variable d'environnement obligatoire absente en mode persistent_confined_ui : {name}"
        ))
    })
}

fn parse_non_nil_uuid(name: &str) -> Result<Uuid, CliError> {
    let raw = read_required_env(name)?;
    let parsed = Uuid::parse_str(&raw)
        .map_err(|_| CliError::InvalidArgument(format!("{name} n'est pas un UUID valide")))?;
    if parsed.is_nil() {
        return Err(CliError::InvalidArgument(format!(
            "{name} ne doit pas être un UUID nul"
        )));
    }
    Ok(parsed)
}

fn parse_optional_non_nil_uuid(name: &str) -> Result<Option<Uuid>, CliError> {
    let Some(raw) = read_env_trimmed(name) else {
        return Ok(None);
    };
    let parsed = Uuid::parse_str(&raw)
        .map_err(|_| CliError::InvalidArgument(format!("{name} n'est pas un UUID valide")))?;
    if parsed.is_nil() {
        return Err(CliError::InvalidArgument(format!(
            "{name} ne doit pas être un UUID nul"
        )));
    }
    Ok(Some(parsed))
}

fn validate_endpoint_url(raw: &str, name: &str, allow_loopback_http: bool) -> Result<(), CliError> {
    let parsed = reqwest::Url::parse(raw)
        .map_err(|err| CliError::InvalidArgument(format!("{name} URL invalide : {err}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CliError::InvalidArgument(format!(
            "{name} ne doit contenir aucun identifiant (userinfo)"
        )));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(CliError::InvalidArgument(format!(
            "{name} ne doit contenir ni query ni fragment"
        )));
    }
    let host = parsed.host_str().unwrap_or("");
    let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1");
    let scheme_ok = parsed.scheme() == "https"
        || (allow_loopback_http && parsed.scheme() == "http" && is_loopback);
    if !scheme_ok {
        return Err(CliError::InvalidArgument(format!(
            "{name} doit utiliser strictement https://"
        )));
    }
    Ok(())
}

pub(crate) fn sibling_daemon_bin() -> Result<PathBuf, CliError> {
    let exe = std::env::current_exe().map_err(|err| {
        CliError::InvalidArgument(format!(
            "impossible de localiser le binaire courant : {err}"
        ))
    })?;
    let name = format!("unleashd{}", std::env::consts::EXE_SUFFIX);
    Ok(exe.with_file_name(name))
}

pub(crate) fn prepare_confined_state_dirs(state_dir: &Path) -> Result<PathBuf, CliError> {
    let data_dir = state_dir.join("data");
    for dir in [
        state_dir.to_path_buf(),
        data_dir.clone(),
        state_dir.join("home"),
        state_dir.join("config"),
        state_dir.join("state"),
    ] {
        std::fs::create_dir_all(&dir).map_err(|err| {
            CliError::InvalidArgument(format!(
                "impossible de créer le répertoire d'état {} : {err}",
                dir.display()
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(
                |err| {
                    CliError::InvalidArgument(format!(
                        "chmod 0700 impossible sur {} : {err}",
                        dir.display()
                    ))
                },
            )?;
        }
    }
    Ok(data_dir)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConfinedStoragePlan {
    DirectLocal {
        data_root: PathBuf,
    },
    LocalWithPersistSync {
        local_data_root: PathBuf,
        persist_sync_dir: PathBuf,
        backups_dir: PathBuf,
    },
}

impl ConfinedStoragePlan {
    fn data_root(&self) -> &Path {
        match self {
            Self::DirectLocal { data_root } => data_root,
            Self::LocalWithPersistSync {
                local_data_root, ..
            } => local_data_root,
        }
    }

    fn cleanup_ephemeral(&self) {
        if let Self::LocalWithPersistSync {
            local_data_root, ..
        } = self
        {
            let _ = std::fs::remove_dir_all(local_data_root);
        }
    }
}

fn ensure_private_dir_0700(dir: &Path) -> Result<(), CliError> {
    std::fs::create_dir_all(dir).map_err(|err| {
        CliError::InvalidArgument(format!(
            "impossible de créer le répertoire {} : {err}",
            dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|err| {
            CliError::InvalidArgument(format!(
                "chmod 0700 impossible sur {} : {err}",
                dir.display()
            ))
        })?;
    }
    Ok(())
}

fn select_local_ephemeral_root_with(
    candidates: &[PathBuf],
    qualifier: &dyn FilesystemQualifier,
) -> Result<PathBuf, CliError> {
    for candidate in candidates {
        if candidate.is_dir() && qualify_local_filesystem_with(candidate, qualifier).is_ok() {
            return Ok(candidate.clone());
        }
    }
    Err(CliError::InvalidArgument(String::from(
        "aucun répertoire temporaire local qualifié disponible (TMPDIR, temp_dir, /dev/shm)",
    )))
}

fn select_local_ephemeral_root() -> Result<PathBuf, CliError> {
    let mut candidates = Vec::new();
    if let Some(tmpdir) = read_env_trimmed("TMPDIR") {
        candidates.push(PathBuf::from(tmpdir));
    }
    let std_tmp = std::env::temp_dir();
    if !candidates.contains(&std_tmp) {
        candidates.push(std_tmp);
    }
    #[cfg(target_os = "linux")]
    {
        let dev_shm = PathBuf::from("/dev/shm");
        if !candidates.contains(&dev_shm) {
            candidates.push(dev_shm);
        }
    }
    select_local_ephemeral_root_with(&candidates, &OsFilesystemQualifier)
}

fn resolve_confined_storage_plan(
    state_dir: &Path,
    data_dir: &Path,
) -> Result<ConfinedStoragePlan, CliError> {
    resolve_confined_storage_plan_with(
        state_dir,
        data_dir,
        &OsFilesystemQualifier,
        select_local_ephemeral_root,
    )
}

fn resolve_confined_storage_plan_with<F>(
    state_dir: &Path,
    data_dir: &Path,
    qualifier: &dyn FilesystemQualifier,
    local_root_fn: F,
) -> Result<ConfinedStoragePlan, CliError>
where
    F: FnOnce() -> Result<PathBuf, CliError>,
{
    if qualify_local_filesystem_with(data_dir, qualifier).is_ok() {
        return Ok(ConfinedStoragePlan::DirectLocal {
            data_root: data_dir.to_path_buf(),
        });
    }
    // Sous gVisor (`9p`) ou PVC NFS, `SQLite` WAL tourne sur un volume local qualifié (ex. `/dev/shm`)
    // avec hydratation fail-closed au démarrage et synchronisation atomique périodique + finale vers `persist`.
    let persist_sync_dir = state_dir.join("persist");
    let backups_dir = state_dir.join("backups");
    ensure_private_dir_0700(&persist_sync_dir)?;
    ensure_private_dir_0700(&backups_dir)?;
    let local_root = local_root_fn()?;
    let suffix = Uuid::new_v4().simple().to_string();
    let local_data_root = local_root.join(format!(
        "unleash-pui-data-{}-{}",
        std::process::id(),
        suffix.get(..8).unwrap_or(&suffix)
    ));
    ensure_private_dir_0700(&local_data_root)?;
    tracing::info!(
        local_data_root = %local_data_root.display(),
        persist_sync_dir = %persist_sync_dir.display(),
        "persistent-ui.storage.local_with_persist_sync"
    );
    Ok(ConfinedStoragePlan::LocalWithPersistSync {
        local_data_root,
        persist_sync_dir,
        backups_dir,
    })
}

async fn hydrate_confined_storage(
    cfg: &PersistentUiRuntimeConfig,
    storage_plan: &ConfinedStoragePlan,
    timeout: Duration,
) -> Result<(), CliError> {
    let ConfinedStoragePlan::LocalWithPersistSync {
        local_data_root,
        persist_sync_dir,
        ..
    } = storage_plan
    else {
        return Ok(());
    };
    if !cfg.daemon_bin.is_file() {
        return Err(CliError::InvalidArgument(format!(
            "binaire unleashd introuvable : {}",
            cfg.daemon_bin.display()
        )));
    }
    let mut cmd = Command::new(&cfg.daemon_bin);
    cmd.arg("--hydrate-only")
        .arg("--data-root")
        .arg(local_data_root)
        .arg("--persist-sync-dir")
        .arg(persist_sync_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    let status = tokio::time::timeout(timeout, cmd.status())
        .await
        .map_err(|_| {
            CliError::InvalidArgument(format!(
                "hydratation SQLite persistent-ui expirée après {} ms",
                timeout.as_millis()
            ))
        })?
        .map_err(|err| {
            CliError::InvalidArgument(format!(
                "impossible d'exécuter unleashd --hydrate-only : {err}"
            ))
        })?;
    if !status.success() {
        return Err(CliError::InvalidArgument(format!(
            "hydratation SQLite persistent-ui refusée (code {:?})",
            status.code()
        )));
    }
    Ok(())
}

pub(crate) fn create_ephemeral_rdv_dir() -> Result<PathBuf, CliError> {
    let base_tmp = select_local_ephemeral_root()?;
    let suffix = Uuid::new_v4().simple().to_string();
    let rdv = base_tmp.join(format!(
        "unleash-pui-{}-{}",
        std::process::id(),
        suffix.get(..8).unwrap_or(&suffix)
    ));
    ensure_private_rendezvous_dir(&rdv)?;
    Ok(rdv)
}

fn build_confined_daemon_args(
    cfg: &PersistentUiRuntimeConfig,
    storage_plan: &ConfinedStoragePlan,
    rdv_dir: &Path,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec![
        "--data-root".into(),
        storage_plan.data_root().as_os_str().to_os_string(),
        "--rendezvous-dir".into(),
        rdv_dir.as_os_str().to_os_string(),
        "--foreground".into(),
        "--ready-json".into(),
        "--verify-integrity-on-boot".into(),
        "--pinned-guard-endpoint".into(),
        cfg.guard_url.as_str().into(),
    ];
    if let ConfinedStoragePlan::LocalWithPersistSync {
        persist_sync_dir,
        backups_dir,
        ..
    } = storage_plan
    {
        args.push("--backups-dir".into());
        args.push(backups_dir.as_os_str().to_os_string());
        args.push("--persist-sync-dir".into());
        args.push(persist_sync_dir.as_os_str().to_os_string());
        args.push("--persist-sync-interval-secs".into());
        args.push("3".into());
    }
    let manual_max_count = std::env::var("UNLEASH_BACKUP_MAX_MANUAL_COUNT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "5".to_owned());
    let manual_max_bytes = std::env::var("UNLEASH_BACKUP_MAX_MANUAL_BYTES")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "536870912".to_owned());
    let manual_auto_prune = std::env::var("UNLEASH_BACKUP_MANUAL_AUTO_PRUNE")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "true".to_owned());
    args.push("--backup-max-manual-count".into());
    args.push(manual_max_count.into());
    args.push("--backup-max-manual-bytes".into());
    args.push(manual_max_bytes.into());
    args.push("--backup-manual-auto-prune".into());
    args.push(manual_auto_prune.into());
    if let Some(ref mtls_dir) = cfg.mtls_dir
        && mtls_dir.join("tls.crt").is_file()
        && mtls_dir.join("tls.key").is_file()
    {
        args.push("--pinned-guard-mtls-dir".into());
        args.push(mtls_dir.as_os_str().to_os_string());
    }
    args
}

fn spawn_confined_daemon(
    cfg: &PersistentUiRuntimeConfig,
    storage_plan: &ConfinedStoragePlan,
    rdv_dir: &Path,
) -> Result<Child, CliError> {
    if !cfg.daemon_bin.is_file() {
        return Err(CliError::InvalidArgument(format!(
            "binaire unleashd introuvable : {}",
            cfg.daemon_bin.display()
        )));
    }
    let mut cmd = Command::new(&cfg.daemon_bin);
    cmd.args(build_confined_daemon_args(cfg, storage_plan, rdv_dir))
        .env("HOME", cfg.state_dir.join("home"))
        .env("XDG_CONFIG_HOME", cfg.state_dir.join("config"))
        .env("XDG_STATE_HOME", cfg.state_dir.join("state"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    if cfg.allow_loopback_http_guard {
        cmd.env("UNLEASH_ALLOW_LOOPBACK_HTTP_GUARD", "1");
    }
    if let Some(data_ws_id) = cfg.data_workspace_id {
        cmd.env(
            "AIGUARD_DATA_WORKSPACE_ID",
            data_ws_id.hyphenated().to_string(),
        );
    }
    if let Some(ref data_ws_slug) = cfg.data_workspace_slug {
        cmd.env("AIGUARD_DATA_WORKSPACE_SLUG", data_ws_slug);
    }
    cmd.spawn().map_err(|err| {
        CliError::InvalidArgument(format!(
            "impossible de démarrer unleashd ({}) : {err}",
            cfg.daemon_bin.display()
        ))
    })
}

pub(crate) async fn wait_daemon_ready(
    child: &mut Child,
    timeout: Duration,
) -> Result<PathBuf, CliError> {
    let stdout = child.stdout.take().ok_or_else(|| {
        CliError::InvalidArgument(String::from("stdout du daemon unleashd indisponible"))
    })?;
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let n = tokio::time::timeout(timeout, reader.read_line(&mut line))
        .await
        .map_err(|_| {
            CliError::InvalidArgument(format!(
                "unleashd n'a pas émis --ready-json en {} ms",
                timeout.as_millis()
            ))
        })?
        .map_err(|err| CliError::InvalidArgument(format!("lecture --ready-json : {err}")))?;
    if n == 0 {
        return Err(CliError::InvalidArgument(String::from(
            "unleashd s'est arrêté avant d'être prêt (vérifier PRAGMA integrity_check / permissions)",
        )));
    }
    let parsed: Value = serde_json::from_str(line.trim())
        .map_err(|err| CliError::InvalidArgument(format!("ligne --ready-json invalide : {err}")))?;
    let sock_str = parsed
        .get("socket_path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CliError::InvalidArgument(String::from("socket_path absent dans --ready-json"))
        })?;
    // Conserver le flux ouvert sur une tâche de drain discrète afin qu'unleashd n'obtienne jamais EPIPE.
    tokio::spawn(async move {
        let mut sink = String::new();
        while reader.read_line(&mut sink).await.ok().unwrap_or(0) > 0 {
            sink.clear();
        }
    });
    Ok(PathBuf::from(sock_str))
}

async fn bootstrap_guard_and_c14(
    socket_path: &Path,
    cfg: &PersistentUiRuntimeConfig,
    timeout: Duration,
) -> Result<(), CliError> {
    let client_cfg = ClientConfig::new(
        socket_path.to_path_buf(),
        ClientKind::Cli,
        env!("CARGO_PKG_VERSION"),
    )
    .with_timeouts(timeout, timeout);
    let mut client = UnleashClient::connect(client_cfg).await?;
    ensure_guard_required(&mut client, cfg).await?;
    ensure_c14_relay_profile(&mut client, cfg).await?;
    Ok(())
}

async fn ensure_guard_required(
    client: &mut UnleashClient,
    cfg: &PersistentUiRuntimeConfig,
) -> Result<(), CliError> {
    let auth_gen = client.hello().authority_generation;
    let policy_resp = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(Uuid::new_v4()),
            query_type: String::from("ReadPolicySummary"),
            project_id: None,
            payload: Map::new(),
        })
        .await?;
    let current_guard = policy_resp.result.get("guard_config");
    let current_guard_mode = current_guard
        .and_then(|g| g.get("guard_mode"))
        .and_then(Value::as_str);
    let current_guard_endpoint = current_guard
        .and_then(|g| g.get("endpoint"))
        .and_then(Value::as_str);
    let current_guard_profile = current_guard
        .and_then(|g| g.get("guard_mapping_profile"))
        .and_then(Value::as_str);
    let current_guard_rev = current_guard
        .and_then(|g| g.get("revision"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let guard_already_aligned = current_guard_mode == Some("guard_required")
        && current_guard_endpoint == Some(cfg.guard_url.as_str())
        && current_guard_profile == Some(APPROVAL_V1_MAPPING_PROFILE);
    if guard_already_aligned {
        return Ok(());
    }

    let has_mtls_certs = cfg
        .mtls_dir
        .as_ref()
        .is_some_and(|dir| dir.join("tls.crt").is_file() && dir.join("tls.key").is_file());
    let transport = if cfg.guard_url.starts_with("http://") {
        "http"
    } else if has_mtls_certs {
        "https_mtls"
    } else {
        "https_tls"
    };
    let mut guard_payload = Map::new();
    guard_payload.insert(
        String::from("config"),
        json!({
            "config_id": "default",
            "guard_mode": "guard_required",
            "endpoint": cfg.guard_url,
            "transport": transport,
            "secret_ref_id": null,
            "evaluate_timeout_ms": 5000,
            "health_check_interval_s": 30,
            "decision_cache_max_age_s": 0,
            "fallback_policy_ref": null,
            "guard_mapping_profile": APPROVAL_V1_MAPPING_PROFILE,
            "reason": "persistent_confined_ui mandatory GuardPort v1.1 (fail-closed)"
        }),
    );
    let receipt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(Uuid::new_v4()),
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            authority_generation: auth_gen,
            actor_ref: None,
            command_type: String::from("ConfigureGuard"),
            project_id: None,
            aggregate_id: auth_gen.as_uuid(),
            expected_revision: Revision::new(current_guard_rev),
            payload: guard_payload,
        })
        .await?;
    if !matches!(
        receipt.state,
        unleash_protocol::ReceiptState::Accepted | unleash_protocol::ReceiptState::Completed
    ) {
        return Err(CliError::InvalidArgument(format!(
            "ConfigureGuard refusé en mode persistent_confined_ui : {:?}",
            receipt.state
        )));
    }
    Ok(())
}

fn build_c14_relay_profile_payload(cfg: &PersistentUiRuntimeConfig) -> Map<String, Value> {
    let mut payload = Map::new();
    payload.insert("provider_kind".into(), json!("aifm_relay"));
    payload.insert(
        "dialect".into(),
        json!({ "kind": "openai_chat_completions", "version": 1 }),
    );
    payload.insert("placement_class".into(), json!("self_hosted_private"));
    payload.insert("endpoint".into(), json!(cfg.c14_relay_url));
    payload.insert("model".into(), json!(cfg.model_profile_id));
    payload.insert("locality".into(), json!("approved_remote"));
    payload.insert("server_management".into(), json!("user_managed"));
    payload.insert("auth".into(), json!({ "kind": "none" }));
    payload.insert(
        "limits".into(),
        json!({
            "max_inflight": 4,
            "connect_timeout_ms": 2000,
            "queue_timeout_ms": 1000,
            "load_timeout_ms": 5000,
            "first_token_timeout_ms": 10000,
            "generation_timeout_ms": 60000
        }),
    );
    payload.insert("declared_capabilities".into(), json!(["text"]));
    payload.insert("pricing".into(), json!({ "kind": "none_local" }));
    if let Some(ref mtls_dir) = cfg.mtls_dir {
        let ca = mtls_dir.join("ca.crt");
        let cert = mtls_dir.join("tls.crt");
        let key = mtls_dir.join("tls.key");
        let mut tls_obj = Map::new();
        if ca.is_file() {
            tls_obj.insert("ca_cert_file".into(), json!(ca.to_string_lossy()));
        }
        if cert.is_file() && key.is_file() {
            tls_obj.insert("client_cert_file".into(), json!(cert.to_string_lossy()));
            tls_obj.insert("client_key_file".into(), json!(key.to_string_lossy()));
        }
        if !tls_obj.is_empty() {
            payload.insert("tls".into(), Value::Object(tls_obj));
        }
    }
    payload
}

async fn ensure_c14_relay_profile(
    client: &mut UnleashClient,
    cfg: &PersistentUiRuntimeConfig,
) -> Result<(), CliError> {
    let auth_gen = client.hello().authority_generation;
    let list_resp = client
        .query(&QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(Uuid::new_v4()),
            query_type: String::from("ListProviderProfiles"),
            project_id: None,
            payload: Map::new(),
        })
        .await?;
    let existing_items = list_resp
        .result
        .get("profiles")
        .or_else(|| list_resp.result.get("items"))
        .and_then(Value::as_array);
    let c14_already_present = existing_items.is_some_and(|items| {
        items.iter().any(|item| {
            item.get("provider_kind").and_then(Value::as_str) == Some("aifm_relay")
                && item.get("endpoint").and_then(Value::as_str) == Some(cfg.c14_relay_url.as_str())
                && item.get("model").and_then(Value::as_str) == Some(cfg.model_profile_id.as_str())
        })
    });
    if c14_already_present {
        return Ok(());
    }

    let payload = build_c14_relay_profile_payload(cfg);
    let receipt = client
        .send_command(&CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_uuid(Uuid::new_v4()),
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            authority_generation: auth_gen,
            actor_ref: None,
            command_type: String::from("SetProviderProfile"),
            project_id: None,
            aggregate_id: Uuid::new_v4(),
            expected_revision: Revision::new(0),
            payload,
        })
        .await?;
    if !matches!(
        receipt.state,
        unleash_protocol::ReceiptState::Accepted | unleash_protocol::ReceiptState::Completed
    ) {
        return Err(CliError::InvalidArgument(format!(
            "SetProviderProfile C14 refusé en mode persistent_confined_ui : {:?}",
            receipt.state
        )));
    }
    Ok(())
}

pub(crate) async fn stop_daemon_gracefully(socket_path: &Path, child: &mut Child) {
    let stop_timeout = Duration::from_millis(1_500);
    let client_cfg = ClientConfig::new(
        socket_path.to_path_buf(),
        ClientKind::Cli,
        env!("CARGO_PKG_VERSION"),
    )
    .with_timeouts(stop_timeout, stop_timeout);
    if let Ok(mut client) = UnleashClient::connect(client_cfg).await {
        let auth_gen = client.hello().authority_generation;
        let daemon_rev = client
            .query(&QueryEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(Uuid::new_v4()),
                query_type: String::from("GetDaemonStatus"),
                project_id: None,
                payload: Map::new(),
            })
            .await
            .ok()
            .and_then(|resp| resp.result.get("revision").and_then(Value::as_u64))
            .unwrap_or(0);
        let mut stop_payload = Map::new();
        stop_payload.insert(
            String::from("reason"),
            Value::String(String::from("persistent_confined_ui SIGTERM pause")),
        );
        stop_payload.insert(String::from("drain_timeout_ms"), Value::from(1_500_u64));
        let _ = client
            .send_command(&CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(Uuid::new_v4()),
                command_id: CommandId::from_uuid(Uuid::new_v4()),
                authority_generation: auth_gen,
                actor_ref: None,
                command_type: String::from("StopDaemon"),
                project_id: None,
                aggregate_id: auth_gen.as_uuid(),
                expected_revision: Revision::new(daemon_rev),
                payload: stop_payload,
            })
            .await;
    }
    terminate_child_gracefully(child).await;
}

async fn terminate_child_gracefully(child: &mut Child) {
    if tokio::time::timeout(Duration::from_millis(3_500), child.wait())
        .await
        .is_ok()
    {
        return;
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
}

async fn wait_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = async {
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn log_persistent_ui_ready(bound_addr: SocketAddr, cfg: &PersistentUiRuntimeConfig) {
    tracing::info!(
        listen_addr = %bound_addr,
        base_path = cfg.base_path.as_deref().unwrap_or(""),
        persistent_workspace_id = %cfg.workspace_id,
        workspace_id = cfg.data_workspace_id.as_ref().map(tracing::field::display),
        data_workspace_slug = ?cfg.data_workspace_slug,
        allow_public_workspace_read = cfg.allow_public_workspace_read,
        guard_mode = REQUIRED_GUARD_MODE,
        model_profile = cfg.model_profile_id.as_str(),
        "persistent-ui.ready"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    struct ReadyFieldCapture {
        fields: Arc<Mutex<Vec<BTreeMap<String, String>>>>,
    }

    struct MapVisitor(BTreeMap<String, String>);

    impl tracing::field::Visit for MapVisitor {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }
    }

    impl tracing::Subscriber for ReadyFieldCapture {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut visitor = MapVisitor(BTreeMap::new());
            event.record(&mut visitor);
            self.fields.lock().expect("capture lock").push(visitor.0);
        }

        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }

    fn sample_runtime_cfg(atelier_ws: Uuid, data_ws: Option<Uuid>) -> PersistentUiRuntimeConfig {
        PersistentUiRuntimeConfig {
            state_dir: PathBuf::from("/tmp/unleash-pui-test"),
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 7432)),
            base_path: Some(String::from("/ws/test")),
            dist_dir: None,
            daemon_bin: PathBuf::from("/usr/local/bin/unleashd"),
            guard_url: String::from("https://guard.internal:8443"),
            allow_loopback_http_guard: false,
            c14_relay_url: String::from("https://aifm.internal/c14"),
            model_profile_id: String::from("sovereign-c14-default"),
            return_url: None,
            workspace_id: atelier_ws,
            tenant_id: Uuid::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888),
            owner_principal_id: String::from("user-alice"),
            workspace_label: Some(String::from("Atelier A")),
            data_workspace_id: data_ws,
            data_workspace_slug: data_ws.map(|_| String::from("ws-rh")),
            data_workspace_label: data_ws.map(|_| String::from("RH")),
            allow_public_workspace_read: false,
            proxy_auth_key_file: PathBuf::from("/run/secrets/hmac.key"),
            mtls_dir: None,
        }
    }

    #[test]
    fn astra_138_ready_log_separates_persistent_workspace_from_data_workspace_id() {
        let atelier_ws = Uuid::from_u128(0xaaaa_1111_2222_3333_4444_5555_6666_7777);
        let data_ws = Uuid::from_u128(0xbbbb_1111_2222_3333_4444_5555_6666_7777);
        let captured = Arc::new(Mutex::new(Vec::new()));
        let subscriber = ReadyFieldCapture {
            fields: Arc::clone(&captured),
        };
        let addr = SocketAddr::from(([127, 0, 0, 1], 7432));

        tracing::subscriber::with_default(subscriber, || {
            log_persistent_ui_ready(addr, &sample_runtime_cfg(atelier_ws, None));
            log_persistent_ui_ready(addr, &sample_runtime_cfg(atelier_ws, Some(data_ws)));
        });

        let events = captured.lock().expect("capture lock");
        let [without_data, with_data] = events.as_slice() else {
            panic!("expected 2 captured ready events, got {}", events.len());
        };

        // Without data workspace: persistent_workspace_id is logged, workspace_id MUST be absent.
        assert_eq!(
            without_data
                .get("persistent_workspace_id")
                .map(String::as_str),
            Some(atelier_ws.to_string().as_str())
        );
        assert!(
            !without_data.contains_key("workspace_id"),
            "workspace_id must not receive atelier workspace_id when data_workspace_id is None: {without_data:?}"
        );

        // With data workspace: persistent_workspace_id == atelier_ws, workspace_id == data_ws.
        assert_eq!(
            with_data.get("persistent_workspace_id").map(String::as_str),
            Some(atelier_ws.to_string().as_str())
        );
        assert_eq!(
            with_data.get("workspace_id").map(String::as_str),
            Some(data_ws.to_string().as_str())
        );
        assert_ne!(
            with_data.get("persistent_workspace_id"),
            with_data.get("workspace_id")
        );
    }

    #[test]
    fn zero_secret_env_rejects_llm_api_keys_and_accepts_aiguard_vars() {
        let ok_vars = vec![
            ("UNLEASH_MODE", "persistent_confined_ui"),
            ("UNLEASH_GUARD_MODE", "required_fail_closed"),
            (
                "AIGUARD_PROXY_AUTH_KEY_FILE",
                "/run/secrets/ui-proxy-hmac.key",
            ),
            ("OPENAI_API_KEY", ""),
        ];
        assert!(enforce_zero_secret_env(ok_vars).is_ok());

        for bad_name in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "CUSTOM_PROVIDER_API_KEY",
            "GITHUB_TOKEN",
        ] {
            let err = enforce_zero_secret_env(vec![(bad_name, "sk-forbidden-value")])
                .expect_err("secret env var must be refused");
            assert!(
                err.to_string().contains("Zero-Secret"),
                "expected Zero-Secret error for {bad_name}, got: {err}"
            );
        }
    }

    #[test]
    fn t_m88_04_c14_relay_profile_mtls_payload_matches_protocol_tls_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("ca.crt"), b"ca-fixture").expect("write ca");
        std::fs::write(dir.path().join("tls.crt"), b"cert-fixture").expect("write cert");
        std::fs::write(dir.path().join("tls.key"), b"key-fixture").expect("write key");

        let mut cfg = sample_runtime_cfg(Uuid::from_u128(0x1234), None);
        cfg.mtls_dir = Some(dir.path().to_path_buf());
        let payload = build_c14_relay_profile_payload(&cfg);
        let parsed: unleash_protocol::SetProviderProfilePayload =
            serde_json::from_value(Value::Object(payload))
                .expect("BUG-M88-04: mTLS C14 relay profile must use ca_cert_file/client_*_file");
        let tls = parsed.tls().expect("tls config must be populated");
        assert_eq!(
            tls.ca_cert_file.as_deref(),
            Some(dir.path().join("ca.crt").to_string_lossy().as_ref())
        );
        assert_eq!(
            tls.client_cert_file.as_deref(),
            Some(dir.path().join("tls.crt").to_string_lossy().as_ref())
        );
        assert_eq!(
            tls.client_key_file.as_deref(),
            Some(dir.path().join("tls.key").to_string_lossy().as_ref())
        );
    }

    #[test]
    fn gvisor_non_local_state_dir_switches_to_local_storage_with_persist_sync_and_mtls_args() {
        let state_root = tempfile::tempdir().expect("state tempdir");
        let local_root = tempfile::tempdir().expect("local tempdir");
        let mtls_dir = tempfile::tempdir().expect("mtls tempdir");
        std::fs::write(mtls_dir.path().join("tls.crt"), b"cert").expect("cert");
        std::fs::write(mtls_dir.path().join("tls.key"), b"key").expect("key");

        let data_dir = state_root.path().join("data");
        std::fs::create_dir_all(&data_dir).expect("data dir");

        let local_plan = resolve_confined_storage_plan_with(
            state_root.path(),
            &data_dir,
            &unleash_platform::SimulatedFilesystemQualifier::local("ext4", "/workspace"),
            || Ok(local_root.path().to_path_buf()),
        )
        .expect("local plan");
        assert_eq!(
            local_plan,
            ConfinedStoragePlan::DirectLocal {
                data_root: data_dir.clone()
            }
        );

        let gvisor_plan = resolve_confined_storage_plan_with(
            state_root.path(),
            &data_dir,
            &unleash_platform::SimulatedFilesystemQualifier::network("9p", "/workspace"),
            || Ok(local_root.path().to_path_buf()),
        )
        .expect("gvisor persist-sync plan");
        match &gvisor_plan {
            ConfinedStoragePlan::LocalWithPersistSync {
                local_data_root,
                persist_sync_dir,
                backups_dir,
            } => {
                assert!(local_data_root.starts_with(local_root.path()));
                assert!(local_data_root.is_dir());
                assert_eq!(persist_sync_dir, &state_root.path().join("persist"));
                assert_eq!(backups_dir, &state_root.path().join("backups"));
            }
            ConfinedStoragePlan::DirectLocal { data_root } => {
                panic!("expected LocalWithPersistSync, got DirectLocal({data_root:?})")
            }
        }

        let mut cfg = sample_runtime_cfg(Uuid::from_u128(0x5678), None);
        cfg.mtls_dir = Some(mtls_dir.path().to_path_buf());
        let args = build_confined_daemon_args(&cfg, &gvisor_plan, Path::new("/dev/shm/rdv"));
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(joined.contains(&String::from("--persist-sync-dir")));
        assert!(joined.contains(&String::from("--backups-dir")));
        assert!(joined.contains(&String::from("--pinned-guard-mtls-dir")));
        assert!(joined.contains(&mtls_dir.path().to_string_lossy().into_owned()));

        gvisor_plan.cleanup_ephemeral();
        assert!(!gvisor_plan.data_root().exists());
    }
}
