// SPDX-License-Identifier: Apache-2.0
//! Sous-commande opt-in `unleash web serve` (`ADR-27`, `.claude/specs/remote-web-ui.md`).
//!
//! Démarre l'hôte Web distant `unleash-web` adossé au socket Unix `0600` d'`unleashd`
//! (zéro port TCP dans `unleashd`), affiche les informations opérateur sur `stderr` (y compris
//! l'unique exposition du code OTP en mode `one_time_code` ou l'avertissement `none` distant)
//! et s'arrête proprement sur `Ctrl-C`/`SIGTERM` sans jamais arrêter `unleashd` (`INV-032`).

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

    /// OPUS-024 : fichier `0600` recevant le jeton de lancement du mode `none` loopback
    /// (sans ce fichier, le lien de lancement est affiché une seule fois sur `stderr`).
    #[arg(long)]
    pub launch_token_file: Option<PathBuf>,

    /// Délai maximal en millisecondes pour attendre l'apparition du socket Unix daemon avant
    /// l'écoute TCP (utile dans les conteneurs distroless sans `/bin/sh` ; `0` = immédiat).
    #[arg(long, default_value_t = 0)]
    pub wait_for_socket_ms: u64,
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
    if cfg.auth_mode == AuthMode::Oidc
        && let Some(ref mut oidc) = cfg.auth.oidc
    {
        oidc.client_secret_file = unleash_web::resolve_oidc_client_secret_file_from_lookup(
            oidc.client_secret_file.as_deref(),
            |key| std::env::var(key).ok(),
        )?;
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
    let otp_output_file = validated
        .config
        .auth
        .one_time_code
        .as_ref()
        .and_then(|otp| otp.output_file.clone());

    let explicit_owned = explicit_socket.map(Path::to_path_buf);
    let socket_path =
        tokio::task::spawn_blocking(move || resolve_socket_path(explicit_owned.as_deref()))
            .await
            .map_err(|err| {
                CliError::InvalidArgument(format!("Join error socket resolve: {err}"))
            })??;

    if args.wait_for_socket_ms > 0 {
        crate::k8s_init::wait_for_unix_socket(
            &socket_path,
            Duration::from_millis(args.wait_for_socket_ms),
        )
        .await?;
    }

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
    if let Some(path) = args.launch_token_file.as_deref() {
        let token = server.initial_launch_token().ok_or_else(|| {
            CliError::InvalidArgument(String::from(
                "--launch-token-file exige auth_mode=none en loopback",
            ))
        })?;
        unleash_platform::assert_not_under_claude(path)?;
        unleash_platform::write_private_file_atomic(path, token.as_bytes())?;
    }

    tracing::info!(
        scheme,
        listen_addr = %bound_addr,
        auth_mode = auth_mode.as_str(),
        unauthenticated_remote_warning = server.unauthenticated_remote_warning(),
        "unleash-web.listening"
    );
    if server.unauthenticated_remote_warning() {
        tracing::warn!(
            auth_mode = auth_mode.as_str(),
            "auth_mode=none actif en mode distant (allow_unauthenticated_remote=true) : protéger par VPN ou reverse proxy authentifiant"
        );
    }
    if server.initial_one_time_code().is_some()
        && let Some(path) = otp_output_file.as_deref()
    {
        tracing::info!(
            otp_output_file = %path.display(),
            "Code unique opérateur écrit en mode 0600 (non journalisé)"
        );
    }
    if !unleash_platform::logging::is_json_log_format_env() {
        let mut err_out = std::io::stderr().lock();
        write_startup_operator_notices(
            &mut err_out,
            scheme,
            bound_addr,
            auth_mode,
            server.unauthenticated_remote_warning(),
            server.initial_one_time_code().map(|c| c.as_str()),
            otp_output_file.as_deref(),
        );
        write_launch_notice(
            &mut err_out,
            &format!("{scheme}://{bound_addr}"),
            server.initial_launch_token().map(|t| t.as_str()),
            args.launch_token_file.as_deref(),
        );
    }

    server.serve_until(wait_shutdown_signal()).await?;
    tracing::info!(
        listen_addr = %bound_addr,
        auth_mode = auth_mode.as_str(),
        "unleash-web.stopped"
    );

    Ok(json!({
        "status": "stopped",
        "listen_addr": bound_addr.to_string(),
        "auth_mode": auth_mode.as_str(),
    }))
}

fn write_startup_operator_notices(
    out: &mut impl std::io::Write,
    scheme: &str,
    bound_addr: SocketAddr,
    auth_mode: AuthMode,
    unauthenticated_remote_warning: bool,
    initial_otp: Option<&str>,
    otp_output_file: Option<&Path>,
) {
    let _ = writeln!(
        out,
        "unleash-web en écoute sur {scheme}://{bound_addr} (auth_mode={auth_mode})"
    );
    if unauthenticated_remote_warning {
        let _ = writeln!(
            out,
            "AVERTISSEMENT : auth_mode=none actif en mode distant (allow_unauthenticated_remote=true). Protéger l'accès par VPN, Tailscale ou reverse proxy authentifiant."
        );
    }
    if let Some(code) = initial_otp {
        if let Some(path) = otp_output_file {
            let _ = writeln!(
                out,
                "Code unique opérateur écrit en mode 0600 dans {} (non affiché sur stderr).",
                path.display()
            );
        } else {
            let _ = writeln!(
                out,
                "Code unique opérateur (affichage unique, non journalisé) : {code}"
            );
        }
    }
}

/// OPUS-024 : remet le lien de lancement `none` loopback sans jamais l'écrire si un fichier `0600` est fourni.
fn write_launch_notice(
    out: &mut impl std::io::Write,
    origin: &str,
    token: Option<&str>,
    token_file: Option<&Path>,
) {
    match (token, token_file) {
        (Some(_), Some(path)) => {
            let _ = writeln!(
                out,
                "Jeton de lancement écrit en mode 0600 dans {} : ouvrir {origin}/#unleash_launch=<contenu du fichier>.",
                path.display()
            );
        }
        (Some(token), None) => {
            let _ = writeln!(
                out,
                "Lien de lancement (affichage unique, non journalisé) : {origin}/#unleash_launch={token}"
            );
        }
        _ => {}
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_notices_never_print_otp_when_output_file_is_configured() {
        let addr: SocketAddr = "127.0.0.1:7432".parse().expect("addr");
        let otp_canary = "ABCD-1234-EF56-7890-ABCD-1234-EF56-7890";
        let path = Path::new("/run/unleash/otp.txt");

        let mut buf_with_file = Vec::new();
        write_startup_operator_notices(
            &mut buf_with_file,
            "http",
            addr,
            AuthMode::OneTimeCode,
            false,
            Some(otp_canary),
            Some(path),
        );
        let text_with_file = String::from_utf8(buf_with_file).expect("utf8");
        assert!(
            text_with_file.contains("/run/unleash/otp.txt") && text_with_file.contains("0600"),
            "confirmation d'écriture 0600 attendue : {text_with_file}"
        );
        assert!(
            !text_with_file.contains(otp_canary),
            "le code OTP ne doit JAMAIS être affiché sur stderr quand output_file est configuré"
        );

        let mut buf_no_file = Vec::new();
        write_startup_operator_notices(
            &mut buf_no_file,
            "http",
            addr,
            AuthMode::OneTimeCode,
            false,
            Some(otp_canary),
            None,
        );
        let text_no_file = String::from_utf8(buf_no_file).expect("utf8");
        assert!(
            text_no_file.contains(otp_canary),
            "le code OTP doit être affiché une fois sur stderr quand output_file est absent"
        );
    }
}
