// SPDX-License-Identifier: Apache-2.0
//! Binaire `unleashd` du daemon utilisateur OVPT Unleash.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use serde_json::json;
use tokio::signal::unix::{SignalKind, signal};
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, UnleashDaemon};

#[derive(Debug, Parser)]
#[command(name = "unleashd", version, about = "OVPT Unleash user daemon")]
struct Args {
    /// Explicit data root directory.
    #[arg(long)]
    data_root: Option<PathBuf>,
    /// Explicit private rendezvous directory (test/isolation use).
    #[arg(long)]
    rendezvous_dir: Option<PathBuf>,
    /// Explicit foreground execution mode.
    #[arg(long)]
    foreground: bool,
    /// Join an existing same-root instance via Hello instead of failing.
    #[arg(long)]
    attach: bool,
    /// Print one JSON readiness line to stdout once ready.
    #[arg(long)]
    ready_json: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    unleash_platform::logging::init_stderr_tracing(unleash_platform::logging::LogLevel::Info);
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        attach = args.attach,
        "Démarrage du daemon OVPT Unleash"
    );
    let cfg = DaemonConfig {
        data_root: args.data_root,
        rendezvous_dir: args.rendezvous_dir,
        attach_if_running: args.attach,
        provider_keyring: unleash_platform::keyring::OsNativeKeyring::detect_default(),
        ..DaemonConfig::default()
    };

    match UnleashDaemon::start(cfg).await {
        Ok(DaemonStartOutcome::AlreadyRunning { hello, socket_path }) => {
            tracing::info!(
                authority_generation = %hello.authority_generation,
                daemon_epoch = hello.daemon_epoch.as_u64(),
                socket_path = %socket_path.display(),
                "Daemon OVPT Unleash déjà actif"
            );
            emit_ready_json(
                args.ready_json,
                &json!({
                    "status": "already_running",
                    "authority_generation": hello.authority_generation,
                    "daemon_epoch": hello.daemon_epoch.as_u64(),
                    "daemon_instance_id": hello.daemon_instance_id,
                    "stream_id": hello.stream_id,
                    "socket_path": socket_path.display().to_string(),
                }),
            );
            ExitCode::SUCCESS
        }
        Ok(DaemonStartOutcome::Started(handle)) => {
            // Le worker d'invocation empaqueté est le binaire voisin du daemon ; sa sélection
            // réveille le tour d'ordonnancement (`REQ-AGENT-005`).
            match std::env::current_exe() {
                Ok(executable) => {
                    let _ = handle
                        .select_packaged_worker(executable.with_file_name("unleash-agent-worker"));
                }
                Err(error) => tracing::warn!(
                    %error,
                    "Chemin du binaire unleashd illisible ; aucun worker d'invocation sélectionné, le tour automatique reste sans exécuteur"
                ),
            }
            tracing::info!(
                authority_generation = %handle.authority_generation(),
                daemon_epoch = handle.daemon_epoch().as_u64(),
                daemon_instance_id = %handle.daemon_instance_id(),
                socket_path = %handle.socket_path().display(),
                "Daemon OVPT Unleash prêt"
            );
            emit_ready_json(
                args.ready_json,
                &json!({
                    "status": "ready",
                    "authority_generation": handle.authority_generation(),
                    "daemon_epoch": handle.daemon_epoch().as_u64(),
                    "daemon_instance_id": handle.daemon_instance_id(),
                    "stream_id": handle.stream_id(),
                    "socket_path": handle.socket_path().display().to_string(),
                }),
            );

            let _ = args.foreground;
            wait_for_stop_or_signal(&handle).await;
            tracing::info!(
                authority_generation = %handle.authority_generation(),
                daemon_epoch = handle.daemon_epoch().as_u64(),
                "Daemon OVPT Unleash arrêté proprement"
            );
            ExitCode::SUCCESS
        }
        Ok(DaemonStartOutcome::Diagnostic(handle)) => {
            tracing::warn!(
                socket_path = %handle.socket_path().display(),
                "Daemon OVPT Unleash démarré en mode diagnostic lecture seule"
            );
            emit_ready_json(
                args.ready_json,
                &json!({
                    "status": "read_only_recovery",
                    "socket_path": handle.socket_path().display().to_string(),
                }),
            );
            wait_for_diagnostic_stop_or_signal(&handle).await;
            tracing::info!("Daemon OVPT Unleash diagnostic arrêté proprement");
            ExitCode::SUCCESS
        }
        Ok(_) => ExitCode::SUCCESS,
        Err(err) => {
            // Avant tout socket, la sortie d'erreur standard est le seul canal : une issue de
            // démarrage y est nommée, avec le chemin refusé et sa remédiation.
            let report = match err.startup_issue() {
                Some(issue) => format!("{issue} : {err}"),
                None => err.to_string(),
            };
            let mut err_out = std::io::stderr().lock();
            let _ = writeln!(err_out, "{report}");
            ExitCode::FAILURE
        }
    }
}

fn emit_ready_json(enabled: bool, line: &serde_json::Value) {
    if enabled {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

async fn wait_for_diagnostic_stop_or_signal(handle: &unleash_daemon::diagnostic::DiagnosticHandle) {
    let mut sigterm = signal(SignalKind::terminate()).ok();
    tokio::select! {
        () = handle.wait_stopped() => {}
        _ = tokio::signal::ctrl_c() => {
            tracing::info!(signal = "SIGINT", "Arrêt gracieux du daemon diagnostic demandé");
            handle.shutdown_graceful().await;
        }
        () = wait_sigterm(&mut sigterm) => {
            tracing::info!(signal = "SIGTERM", "Arrêt gracieux du daemon diagnostic demandé");
            handle.shutdown_graceful().await;
        }
    }
}

async fn wait_for_stop_or_signal(handle: &unleash_daemon::DaemonHandle) {
    let mut sigterm = signal(SignalKind::terminate()).ok();

    tokio::select! {
        _ = handle.wait_stopped() => {}
        _ = tokio::signal::ctrl_c() => {
            tracing::info!(signal = "SIGINT", "Arrêt gracieux du daemon OVPT Unleash demandé");
            let _ = handle.shutdown_graceful("SIGINT").await;
        }
        () = wait_sigterm(&mut sigterm) => {
            tracing::info!(signal = "SIGTERM", "Arrêt gracieux du daemon OVPT Unleash demandé");
            let _ = handle.shutdown_graceful("SIGTERM").await;
        }
    }
}

async fn wait_sigterm(sig: &mut Option<tokio::signal::unix::Signal>) {
    match sig {
        Some(s) => {
            let _ = s.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}
