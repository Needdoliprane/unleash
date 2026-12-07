// SPDX-License-Identifier: Apache-2.0
//! Sous-commande opt-in `unleash web serve` (`ADR-27`, `.claude/specs/remote-web-ui.md`).
//!
//! Démarre l'hôte Web distant `unleash-web` adossé au socket Unix `0600` d'`unleashd`
//! (zéro port TCP dans `unleashd`), affiche les informations opérateur sur `stderr` (y compris
//! l'unique exposition du code OTP en mode `one_time_code` ou l'avertissement `none` distant)
//! et s'arrête proprement sur `Ctrl-C`/`SIGTERM` sans jamais arrêter `unleashd` (`INV-032`).

use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::time::Duration;

use clap::{Args, Subcommand};
use serde_json::{Value, json};
use unleash_client::ClientConfig;
use unleash_protocol::ClientKind;
use unleash_web::{AuthMode, WebConfig, WebServer, WebServerOptions};

use crate::{CliError, resolve_socket_path};

/// Sous-commandes `unleash web`.
#[derive(Debug, Subcommand)]
pub enum WebCommand {
    /// Démarre l'hôte Web distant opt-in `unleash-web` (défaut : `127.0.0.1:7432`, `auth_mode = none`).
    Serve(WebServeArgs),
}

/// Options CLI de `unleash web serve`.
#[derive(Debug, Clone, Args)]
pub struct WebServeArgs {
    /// Fichier TOML `[web]` optionnel (défaut sans `--config` : `127.0.0.1:7432`, `auth_mode = none`).
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Surcharge l'adresse d'écoute TCP (ex. `127.0.0.1:7432` ou `0.0.0.0:7432`).
    #[arg(long)]
    pub listen: Option<SocketAddr>,

    /// Surcharge le mode d'authentification (`none`, `one_time_code`, `password`, `oidc`, `trusted_proxy`).
    #[arg(long, value_parser = parse_auth_mode)]
    pub auth_mode: Option<AuthMode>,

    /// Opt-in explicite autorisant `auth_mode = none` hors loopback (VPN/Tailscale/tunnel privé uniquement).
    #[arg(long, default_value_t = false)]
    pub allow_unauthenticated_remote: bool,

    /// Surcharge le répertoire des assets statiques compilés (`apps/gui-renderer/dist`).
    #[arg(long)]
    pub dist_dir: Option<PathBuf>,
}

fn parse_auth_mode(raw: &str) -> Result<AuthMode, String> {
    AuthMode::from_str(raw).map_err(|err| err.to_string())
}

/// Construit et valide la configuration [`WebConfig`] issue des options CLI `unleash web serve`.
///
/// # Errors
/// Retourne [`CliError::Web`] si le fichier TOML est invalide ou si la validation fail-closed échoue.
pub fn build_web_config(args: &WebServeArgs) -> Result<WebConfig, CliError> {
    let mut cfg = match &args.config {
        Some(path) => WebConfig::load_from_file(path)?,
        None => WebConfig::default(),
    };
    if let Some(addr) = args.listen {
        cfg.listen_addr = addr;
    }
    if let Some(mode) = args.auth_mode {
        cfg.auth_mode = mode;
    }
    if args.allow_unauthenticated_remote {
        cfg.allow_unauthenticated_remote = true;
    }
    if let Some(ref dist) = args.dist_dir {
        cfg.dist_dir = Some(dist.clone());
    }
    Ok(cfg)
}

/// Exécute `unleash web serve` jusqu'à réception d'un signal `Ctrl-C` ou `SIGTERM`.
///
/// # Errors
/// Retourne [`CliError::Web`] ou [`CliError::Platform`] si la validation fail-closed, le socket
/// ou l'écoute TCP échoue.
pub async fn run_web_command(
    action: &WebCommand,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    match action {
        WebCommand::Serve(args) => run_serve(args, explicit_socket, timeout).await,
    }
}

async fn run_serve(
    args: &WebServeArgs,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    // Valider la configuration en mode fail-closed avant de résoudre le socket ou d'ouvrir un port.
    let cfg = build_web_config(args)?;
    let validated = cfg.validate()?;

    let explicit_owned = explicit_socket.map(Path::to_path_buf);
    let socket_path =
        tokio::task::spawn_blocking(move || resolve_socket_path(explicit_owned.as_deref()))
            .await
            .map_err(|err| {
                CliError::InvalidArgument(format!("Join error socket resolve: {err}"))
            })??;

    let client_cfg = ClientConfig::new(socket_path, ClientKind::Gui, env!("CARGO_PKG_VERSION"))
        .with_timeouts(timeout, timeout);
    let server =
        WebServer::bind_validated(validated, client_cfg, WebServerOptions::default()).await?;

    let bound_addr = server.local_addr();
    let auth_mode = server.auth_mode();
    let scheme = if server.is_native_tls() {
        "https"
    } else {
        "http"
    };

    {
        let mut err_out = std::io::stderr().lock();
        let _ = writeln!(
            err_out,
            "unleash-web en écoute sur {scheme}://{bound_addr} (auth_mode={auth_mode})"
        );
        if server.unauthenticated_remote_warning() {
            let _ = writeln!(
                err_out,
                "AVERTISSEMENT : auth_mode=none actif hors loopback (allow_unauthenticated_remote=true). Protéger l'accès par VPN, Tailscale ou reverse proxy authentifiant."
            );
        }
        if let Some(code) = server.initial_one_time_code() {
            let _ = writeln!(
                err_out,
                "Code unique opérateur (affichage unique, non journalisé) : {}",
                code.as_str()
            );
        }
    }

    server.serve_until(wait_shutdown_signal()).await?;

    Ok(json!({
        "status": "stopped",
        "listen_addr": bound_addr.to_string(),
        "auth_mode": auth_mode.as_str(),
    }))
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
