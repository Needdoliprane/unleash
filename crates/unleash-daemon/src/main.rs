// SPDX-License-Identifier: Apache-2.0
//! Binaire `unleashd` du daemon utilisateur OVPT Unleash.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod persist_sync_loop;
mod shutdown_status;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::Parser;
use serde_json::json;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use unleash_daemon::{DaemonConfig, DaemonStartOutcome, StoreOverrides, UnleashDaemon};
use unleash_store::persist_sync::{
    DEFAULT_RETAINED_GENERATIONS, DEFAULT_WRITER_LOCK_TIMEOUT, HydrationOutcome,
    LocalDataFingerprint, PersistWriterLock, acquire_persist_writer_lock,
    hydrate_from_persist_root, hydrate_from_persist_root_holding_lock, local_data_fingerprint,
    sync_live_snapshot,
};

use crate::persist_sync_loop::{PersistSyncRetryState, SyncLogAction};

#[derive(Debug, Parser)]
#[command(name = "unleashd", version, about = "OVPT Unleash user daemon")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Flags CLI indépendants exposés par `unleashd` (--hydrate-only, --foreground, --attach, --ready-json)"
)]
struct Args {
    /// Explicit data root directory.
    #[arg(long)]
    data_root: Option<PathBuf>,
    /// Explicit backups directory (offloads backups from ephemeral `emptyDir` in K8s).
    #[arg(long)]
    backups_dir: Option<PathBuf>,
    /// Maximum number of retained manual backups under `--backups-dir` (`CLD-077`, `>= 1`).
    #[arg(long)]
    backup_max_manual_count: Option<usize>,
    /// Maximum cumulative size in bytes for retained manual backups under `--backups-dir` (`CLD-077`, `>= 1`).
    #[arg(long)]
    backup_max_manual_bytes: Option<u64>,
    /// Whether oldest completed manual backups are auto-pruned FIFO to stay within bounds (`CLD-077`).
    #[arg(long)]
    backup_manual_auto_prune: Option<bool>,
    /// Optional persistent sync root for periodic atomic `SQLite` snapshots (K8s NFS PVC).
    #[arg(long)]
    persist_sync_dir: Option<PathBuf>,
    /// Interval in seconds between periodic `SQLite` snapshot checks when `--persist-sync-dir` is set.
    #[arg(long, default_value_t = 3)]
    persist_sync_interval_secs: u64,
    /// Hydrate `--data-root` fail-closed from `--persist-sync-dir` and exit without starting the daemon.
    #[arg(long)]
    hydrate_only: bool,
    /// Periodically publish a standalone ledger and its referenced objects.
    #[arg(long, requires = "data_root", conflicts_with = "attach")]
    snapshot_dir: Option<PathBuf>,
    /// Restore the published snapshot into an empty local data root, then exit.
    #[arg(long, requires = "data_root", conflicts_with_all = ["attach", "snapshot_dir", "foreground", "ready_json", "hydrate_only"])]
    restore_snapshot_from: Option<PathBuf>,
    /// Verify `PRAGMA integrity_check` on any existing authority database under `--data-root` before startup.
    #[arg(long)]
    verify_integrity_on_boot: bool,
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
    /// Pin `guard_required` towards this AI-Guard endpoint for the whole process lifetime.
    #[arg(long)]
    pinned_guard_endpoint: Option<String>,
    /// Pin read-only mTLS directory (`tls.crt`, `tls.key`, optional `ca.crt`) for `HttpsMtls` `GuardPort`.
    #[arg(long)]
    pinned_guard_mtls_dir: Option<PathBuf>,
}

#[tokio::main]
#[expect(
    clippy::too_many_lines,
    reason = "Point d'entrée unique de cycle de vie du daemon (hydratation, démarrage, sync périodique, arrêt propre)"
)]
async fn main() -> ExitCode {
    let args = Args::parse();
    let default_service = if args.hydrate_only {
        "init-unleashd-dirs"
    } else {
        "unleashd"
    };
    unleash_platform::logging::init_service_tracing(
        default_service,
        unleash_platform::logging::LogLevel::Info,
        !args.ready_json,
    );

    if args.hydrate_only {
        return run_hydrate_only(&args);
    }
    if let (Some(root), Some(volume)) = (&args.data_root, &args.restore_snapshot_from) {
        if let Err(error) = unleash_store::backup::restore_snapshot(root, volume) {
            tracing::error!(error_code = "SNAPSHOT_RESTORE_FAILED", %error, "Restauration refusée");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    if let Err(error) =
        unleash_daemon::ha_leader::validate_daemon_ha_environment(std::env::vars_os())
    {
        tracing::error!(error_code = "HA_COORDINATOR_UNAVAILABLE", %error, "Démarrage refusé");
        return ExitCode::FAILURE;
    }
    if let Err(error) =
        unleash_model_router::transport::enforce_airgap_zero_cloud_llm_env(std::env::vars(), false)
    {
        tracing::error!(error_code = "AIRGAP_CLOUD_LLM_KEY_FORBIDDEN", %error, "Démarrage refusé (ARB-2)");
        return ExitCode::FAILURE;
    }
    if args.verify_integrity_on_boot
        && let Some(ref data_root) = args.data_root
    {
        match unleash_store::persist_sync::verify_existing_local_db_integrity(data_root) {
            Ok(checked) => {
                tracing::info!(
                    data_root = %data_root.display(),
                    existing_db_verified = checked,
                    "Vérification PRAGMA integrity_check au démarrage réussie"
                );
            }
            Err(err) => {
                tracing::error!(
                    error_code = "SQLITE_INTEGRITY_CHECK_FAILED",
                    error = %err,
                    "Échec vérification PRAGMA integrity_check au démarrage (fail-closed)"
                );
                if !unleash_platform::logging::is_json_log_format_env() {
                    let mut err_out = std::io::stderr().lock();
                    let _ = writeln!(
                        err_out,
                        "Échec vérification PRAGMA integrity_check au démarrage (fail-closed) : {err}"
                    );
                }
                return ExitCode::FAILURE;
            }
        }
    }
    if args.persist_sync_dir.is_some() && !(1..=3600).contains(&args.persist_sync_interval_secs) {
        tracing::error!(
            error_code = "INVALID_ARGUMENT",
            persist_sync_interval_secs = args.persist_sync_interval_secs,
            "--persist-sync-interval-secs doit être compris entre 1 et 3600"
        );
        if !unleash_platform::logging::is_json_log_format_env() {
            let mut err_out = std::io::stderr().lock();
            let _ = writeln!(
                err_out,
                "--persist-sync-interval-secs doit être compris entre 1 et 3600"
            );
        }
        return ExitCode::FAILURE;
    }

    let backup_max_manual_count = match args.backup_max_manual_count {
        Some(v) => Some(v),
        None => match parse_env_usize("UNLEASH_BACKUP_MAX_MANUAL_COUNT") {
            Ok(v) => v,
            Err(err) => {
                tracing::error!(
                    error_code = "INVALID_ARGUMENT",
                    error = %err,
                    "Variable UNLEASH_BACKUP_MAX_MANUAL_COUNT invalide"
                );
                return ExitCode::FAILURE;
            }
        },
    };
    let backup_max_manual_bytes = match args.backup_max_manual_bytes {
        Some(v) => Some(v),
        None => match parse_env_u64("UNLEASH_BACKUP_MAX_MANUAL_BYTES") {
            Ok(v) => v,
            Err(err) => {
                tracing::error!(
                    error_code = "INVALID_ARGUMENT",
                    error = %err,
                    "Variable UNLEASH_BACKUP_MAX_MANUAL_BYTES invalide"
                );
                return ExitCode::FAILURE;
            }
        },
    };
    let backup_manual_auto_prune = match args.backup_manual_auto_prune {
        Some(v) => Some(v),
        None => match parse_env_bool("UNLEASH_BACKUP_MANUAL_AUTO_PRUNE") {
            Ok(v) => v,
            Err(err) => {
                tracing::error!(
                    error_code = "INVALID_ARGUMENT",
                    error = %err,
                    "Variable UNLEASH_BACKUP_MANUAL_AUTO_PRUNE invalide"
                );
                return ExitCode::FAILURE;
            }
        },
    };

    if backup_max_manual_count == Some(0) || backup_max_manual_bytes == Some(0) {
        tracing::error!(
            error_code = "INVALID_ARGUMENT",
            backup_max_manual_count = ?backup_max_manual_count,
            backup_max_manual_bytes = ?backup_max_manual_bytes,
            "--backup-max-manual-count et --backup-max-manual-bytes doivent être strictement positifs"
        );
        return ExitCode::FAILURE;
    }

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        attach = args.attach,
        "Démarrage du daemon OVPT Unleash"
    );

    // Mandat 193 §1.C : lorsque `--persist-sync-dir` est actif, acquérir le verrou exclusif
    // `.writer.lock` AVANT d'ouvrir SQLite RW (sérialise tout pod sortant en `final_sync`) et
    // rafraîchir le ledger local sous verrou si `current` a avancé depuis `init-unleashd-dirs`.
    let persist_writer_lock = if let Some(ref persist_dir) = args.persist_sync_dir {
        let pd = persist_dir.clone();
        let dr = args.data_root.clone();
        match tokio::task::spawn_blocking(
            move || -> Result<PersistWriterLock, unleash_store::StoreError> {
                let lock = acquire_persist_writer_lock(&pd, DEFAULT_WRITER_LOCK_TIMEOUT)?;
                if let Some(ref data_root) = dr {
                    let outcome = hydrate_from_persist_root_holding_lock(&pd, data_root, &lock)?;
                    match outcome {
                        HydrationOutcome::FreshEmpty => {}
                        HydrationOutcome::LocalRetained { published_dir } => {
                            tracing::debug!(
                                published_dir = %published_dir.display(),
                                data_root = %data_root.display(),
                                "Rattrapage sous verrou écrivain : base locale déjà alignée"
                            );
                        }
                        HydrationOutcome::Restored {
                            source_dir,
                            source_kind,
                            db_sha256,
                        } => {
                            tracing::info!(
                                source_dir = %source_dir.display(),
                                ?source_kind,
                                db_sha256 = %db_sha256,
                                data_root = %data_root.display(),
                                "Base locale réalignée sous verrou écrivain avant ouverture SQLite"
                            );
                        }
                    }
                }
                Ok(lock)
            },
        )
        .await
        {
            Ok(Ok(lock)) => Some(lock),
            Ok(Err(err)) => {
                tracing::error!(
                    error_code = "PERSIST_WRITER_LOCK_FAILED",
                    error = %err,
                    "Impossible d'acquérir le verrou écrivain ou de réaligner la persistance avant démarrage"
                );
                return ExitCode::FAILURE;
            }
            Err(err) => {
                tracing::error!(
                    error_code = "PERSIST_WRITER_LOCK_ABORTED",
                    error = %err,
                    "Tâche d'acquisition du verrou écrivain interrompue"
                );
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let store_overrides = StoreOverrides {
        backups_dir: args.backups_dir.clone(),
        manual_backup_max_count: backup_max_manual_count,
        manual_backup_max_total_bytes: backup_max_manual_bytes,
        manual_backup_auto_prune: backup_manual_auto_prune,
        ..StoreOverrides::default()
    };
    let cfg = DaemonConfig {
        data_root: args.data_root.clone(),
        rendezvous_dir: args.rendezvous_dir,
        attach_if_running: args.attach,
        pinned_guard_endpoint: args.pinned_guard_endpoint,
        pinned_guard_mtls_dir: args.pinned_guard_mtls_dir,
        provider_keyring: unleash_platform::keyring::OsNativeKeyring::detect_default(),
        allow_loopback_http_guard: parse_allow_loopback_http_guard(
            std::env::var_os("UNLEASH_ALLOW_LOOPBACK_HTTP_GUARD").as_deref(),
        ),
        store_overrides,
        restore_activation_supported: args.persist_sync_dir.is_none()
            && args.snapshot_dir.is_none(),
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
                    error_code = "DAEMON_EXECUTABLE_PATH_UNREADABLE",
                    %error,
                    "Chemin du binaire unleashd illisible ; aucun worker d'invocation sélectionné, le tour automatique reste sans exécuteur"
                ),
            }
            let persist_sync_guard = args.persist_sync_dir.clone().map(|persist_dir| {
                spawn_persist_sync_task(
                    handle.data_root().to_path_buf(),
                    persist_dir,
                    Duration::from_secs(args.persist_sync_interval_secs),
                    persist_writer_lock,
                )
            });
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
            let mut exit_code = wait_and_snapshot(&handle, args.snapshot_dir).await;
            if let Some(guard) = persist_sync_guard {
                exit_code = guard.stop_and_final_sync(exit_code).await;
            }
            if exit_code != ExitCode::SUCCESS {
                return exit_code;
            }
            tracing::info!(
                authority_generation = %handle.authority_generation(),
                daemon_epoch = handle.daemon_epoch().as_u64(),
                "Daemon OVPT Unleash arrêté proprement"
            );
            exit_code
        }
        Ok(DaemonStartOutcome::Diagnostic(handle)) => {
            tracing::warn!(
                error_code = "DAEMON_READ_ONLY_RECOVERY_MODE",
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
            tracing::error!(
                error_code = "DAEMON_STARTUP_FAILED",
                error = %report,
                "Échec au démarrage du daemon OVPT Unleash"
            );
            if !unleash_platform::logging::is_json_log_format_env() {
                let mut err_out = std::io::stderr().lock();
                let _ = writeln!(err_out, "{report}");
            }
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

async fn wait_for_stop_or_signal(handle: &unleash_daemon::DaemonHandle) -> ExitCode {
    let mut sigterm = signal(SignalKind::terminate()).ok();

    let report = tokio::select! {
        report = handle.wait_stopped() => report,
        _ = tokio::signal::ctrl_c() => {
            tracing::info!(signal = "SIGINT", "Arrêt gracieux du daemon OVPT Unleash demandé");
            handle.shutdown_graceful("SIGINT").await.ok()
        }
        () = wait_sigterm(&mut sigterm) => {
            tracing::info!(signal = "SIGTERM", "Arrêt gracieux du daemon OVPT Unleash demandé");
            handle.shutdown_graceful("SIGTERM").await.ok()
        }
    };
    shutdown_status::drain_exit(report.map(|r| r.outcome))
}

async fn wait_sigterm(sig: &mut Option<tokio::signal::unix::Signal>) {
    match sig {
        Some(s) => {
            let _ = s.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}

fn run_hydrate_only(args: &Args) -> ExitCode {
    let Some(ref data_root) = args.data_root else {
        tracing::error!(
            error_code = "INVALID_ARGUMENT",
            "--hydrate-only exige --data-root"
        );
        if !unleash_platform::logging::is_json_log_format_env() {
            let mut err_out = std::io::stderr().lock();
            let _ = writeln!(err_out, "--hydrate-only exige --data-root");
        }
        return ExitCode::FAILURE;
    };
    let Some(ref persist_dir) = args.persist_sync_dir else {
        tracing::error!(
            error_code = "INVALID_ARGUMENT",
            "--hydrate-only exige --persist-sync-dir"
        );
        if !unleash_platform::logging::is_json_log_format_env() {
            let mut err_out = std::io::stderr().lock();
            let _ = writeln!(err_out, "--hydrate-only exige --persist-sync-dir");
        }
        return ExitCode::FAILURE;
    };
    match hydrate_from_persist_root(persist_dir, data_root) {
        Ok(HydrationOutcome::FreshEmpty) => {
            tracing::info!(
                persist_dir = %persist_dir.display(),
                data_root = %data_root.display(),
                "Volume persistant vierge : démarrage initial propre autorisé"
            );
            ExitCode::SUCCESS
        }
        Ok(HydrationOutcome::Restored {
            source_dir,
            source_kind,
            db_sha256,
        }) => {
            tracing::info!(
                source_dir = %source_dir.display(),
                ?source_kind,
                db_sha256 = %db_sha256,
                data_root = %data_root.display(),
                "Hydratation SQLite vérifiée terminée avec succès"
            );
            ExitCode::SUCCESS
        }
        Ok(HydrationOutcome::LocalRetained { published_dir }) => {
            tracing::info!(
                published_dir = %published_dir.display(),
                data_root = %data_root.display(),
                "Base locale conservée : même lignée, position au moins égale à la publication"
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            tracing::error!(
                error_code = "HYDRATION_FAILED",
                error = %err,
                "Hydratation fail-closed refusée"
            );
            if !unleash_platform::logging::is_json_log_format_env() {
                let mut err_out = std::io::stderr().lock();
                let _ = writeln!(err_out, "Hydratation fail-closed refusée : {err}");
            }
            ExitCode::FAILURE
        }
    }
}

struct PersistSyncGuard {
    stop_tx: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
    data_root: PathBuf,
    persist_dir: PathBuf,
    /// Maintenu vivant jusqu'après l'achèvement de `final_sync` pour sérialiser tout pod successeur.
    writer_lock: Option<PersistWriterLock>,
}

impl PersistSyncGuard {
    async fn stop_and_final_sync(self, mut status: ExitCode) -> ExitCode {
        let _ = self.stop_tx.send(true);
        if let Err(err) = self.task.await {
            tracing::error!(
                error_code = "PERSIST_SYNC_TASK_ABORTED",
                %err,
                "Synchronisation périodique interrompue"
            );
            status = ExitCode::FAILURE;
        }
        let final_exit =
            shutdown_status::final_sync(self.data_root, self.persist_dir, status).await;
        drop(self.writer_lock);
        final_exit
    }
}

fn handle_persist_sync_step(
    step: Result<
        Result<
            (
                Option<LocalDataFingerprint>,
                Option<unleash_store::persist_sync::PersistSyncOutcome>,
            ),
            unleash_store::StoreError,
        >,
        tokio::task::JoinError,
    >,
    last_synced_fp: &mut Option<LocalDataFingerprint>,
    retry_state: &mut PersistSyncRetryState,
) -> Duration {
    match step {
        Ok(Ok((fp, Some(outcome)))) => {
            *last_synced_fp = fp;
            if let Some(recovery) = retry_state.on_success() {
                tracing::info!(
                    generation = %outcome.generation_name,
                    prior_failures = recovery.prior_failures,
                    suppressed_warnings = recovery.suppressed_warnings,
                    "Synchronisation SQLite périodique rétablie"
                );
            } else {
                tracing::debug!(
                    generation = %outcome.generation_name,
                    db_bytes = outcome.db_bytes,
                    pruned = outcome.pruned_generations,
                    "Instantané SQLite périodique synchronisé atomiquement"
                );
            }
            retry_state.base_interval()
        }
        Ok(Ok((fp, None))) => {
            if last_synced_fp.is_none() {
                *last_synced_fp = fp;
            }
            retry_state.base_interval()
        }
        Ok(Err(err)) => {
            let decision = retry_state.on_error(&err, Instant::now());
            match decision.log_action {
                SyncLogAction::EmitPermanentError { error_code } => {
                    tracing::error!(
                        error_code,
                        %err,
                        next_probe_secs = decision.next_delay.as_secs(),
                        "Synchronisation SQLite périodique bloquée par une divergence structurelle (arrêt des réessais rapides)"
                    );
                }
                SyncLogAction::EmitTransientWarn {
                    error_code,
                    suppressed_warnings,
                } => {
                    tracing::warn!(
                        error_code,
                        %err,
                        suppressed_warnings,
                        next_retry_secs = decision.next_delay.as_secs(),
                        "Échec temporaire de synchronisation SQLite périodique ; reprise différée"
                    );
                }
                SyncLogAction::Suppress => {}
            }
            decision.next_delay
        }
        Err(err) => {
            tracing::warn!(
                error_code = "PERSIST_SYNC_TASK_PANICKED",
                %err,
                "Erreur interne de la tâche de synchronisation périodique"
            );
            retry_state.base_interval()
        }
    }
}

fn spawn_persist_sync_task(
    data_root: PathBuf,
    persist_dir: PathBuf,
    interval: Duration,
    writer_lock: Option<PersistWriterLock>,
) -> PersistSyncGuard {
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let loop_data_root = data_root.clone();
    let loop_persist_dir = persist_dir.clone();
    let task = tokio::spawn(async move {
        let mut last_synced_fp = None;
        let mut retry_state = PersistSyncRetryState::new(interval);
        loop {
            let dr = loop_data_root.clone();
            let pd = loop_persist_dir.clone();
            let prev_fp = last_synced_fp.clone();
            let step = tokio::task::spawn_blocking(move || {
                let fp = local_data_fingerprint(&dr)?;
                let current_exists = pd.join("current").exists();
                let should_sync = match (&fp, &prev_fp) {
                    (None, _) => false,
                    (Some(_), None) => !current_exists || prev_fp.is_none(),
                    (Some(cur), Some(prev)) => cur != prev || !current_exists,
                };
                if should_sync {
                    let outcome = sync_live_snapshot(&dr, &pd, DEFAULT_RETAINED_GENERATIONS)?;
                    Ok::<_, unleash_store::StoreError>((fp, Some(outcome)))
                } else {
                    Ok((fp, None))
                }
            })
            .await;

            let next_sleep = handle_persist_sync_step(step, &mut last_synced_fp, &mut retry_state);

            tokio::select! {
                () = tokio::time::sleep(next_sleep) => {}
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });
    PersistSyncGuard {
        stop_tx,
        task,
        data_root,
        persist_dir,
        writer_lock,
    }
}

async fn wait_and_snapshot(
    handle: &unleash_daemon::DaemonHandle,
    snapshot_dir: Option<PathBuf>,
) -> ExitCode {
    let stop = wait_for_stop_or_signal(handle);
    let Some(volume) = snapshot_dir else {
        return stop.await;
    };
    tokio::pin!(stop);
    let mut timer = tokio::time::interval(Duration::from_secs(30));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_fp: Option<LocalDataFingerprint> = None;
    loop {
        let shutdown = tokio::select! {
            status = &mut stop => Some(status),
            _ = timer.tick() => None,
        };
        let root = handle.data_root().to_owned();
        let dest = volume.clone();
        let prev_fp = last_fp.clone();
        let publish_fut = tokio::task::spawn_blocking(move || {
            let fp = local_data_fingerprint(&root)?;
            let exists = dest.join("data/db.sqlite").is_file();
            if exists && fp.is_some() && fp == prev_fp {
                return Ok::<_, unleash_store::StoreError>(fp);
            }
            match unleash_store::backup::publish_snapshot(&root, &dest) {
                Ok(()) | Err(unleash_store::StoreError::SnapshotUnchanged) => Ok(fp),
                Err(err) => Err(err),
            }
        });
        let result = if shutdown.is_some() {
            tokio::time::timeout(Duration::from_secs(20), publish_fut)
                .await
                .map_err(|_| "délai de publication finale d'instantané dépassé (20 s)")
        } else {
            Ok(publish_fut.await)
        };
        match result {
            Ok(Ok(Ok(fp))) => last_fp = fp,
            other => {
                tracing::error!(
                    error_code = "SNAPSHOT_PUBLISH_FAILED",
                    ?other,
                    "Publication de l'instantané en échec"
                );
                if shutdown.is_some() {
                    return ExitCode::FAILURE;
                }
            }
        }
        if let Some(status) = shutdown {
            return status;
        }
    }
}

fn parse_allow_loopback_http_guard(raw: Option<&std::ffi::OsStr>) -> bool {
    raw.and_then(std::ffi::OsStr::to_str)
        .is_some_and(|v| v.trim() == "1")
}

fn parse_env_usize(name: &str) -> Result<Option<usize>, String> {
    let Some(raw) = std::env::var_os(name) else {
        return Ok(None);
    };
    let text = raw
        .to_str()
        .ok_or_else(|| format!("{name} n'est pas en UTF-8 valide"))?
        .trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<usize>()
        .map(Some)
        .map_err(|err| format!("{name}='{text}' : {err}"))
}

fn parse_env_u64(name: &str) -> Result<Option<u64>, String> {
    let Some(raw) = std::env::var_os(name) else {
        return Ok(None);
    };
    let text = raw
        .to_str()
        .ok_or_else(|| format!("{name} n'est pas en UTF-8 valide"))?
        .trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<u64>()
        .map(Some)
        .map_err(|err| format!("{name}='{text}' : {err}"))
}

fn parse_env_bool(name: &str) -> Result<Option<bool>, String> {
    let Some(raw) = std::env::var_os(name) else {
        return Ok(None);
    };
    let text = raw
        .to_str()
        .ok_or_else(|| format!("{name} n'est pas en UTF-8 valide"))?
        .trim();
    if text.is_empty() {
        return Ok(None);
    }
    match text.to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(Some(true)),
        "false" | "0" => Ok(Some(false)),
        _ => Err(format!("{name}='{text}' : attendu true/false ou 1/0")),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::parse_allow_loopback_http_guard;

    #[test]
    fn allow_loopback_http_guard_is_strictly_opt_in() {
        assert!(parse_allow_loopback_http_guard(Some(OsStr::new("1"))));
        assert!(parse_allow_loopback_http_guard(Some(OsStr::new(" 1 "))));
        assert!(!parse_allow_loopback_http_guard(None));
        assert!(!parse_allow_loopback_http_guard(Some(OsStr::new(""))));
        assert!(!parse_allow_loopback_http_guard(Some(OsStr::new("0"))));
        assert!(!parse_allow_loopback_http_guard(Some(OsStr::new("true"))));
    }
}
