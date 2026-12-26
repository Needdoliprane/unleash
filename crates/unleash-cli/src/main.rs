// SPDX-License-Identifier: Apache-2.0
//! Binaire `unleash` de la ligne de commande OVPT Unleash.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::io::Write;
use std::process::ExitCode;

use clap::{CommandFactory, FromArgMatches};
use serde_json::{Value, json};
use unleash_aifm_bootstrap::BootstrapError;
use unleash_cli::dev_seed::DevSeedError;
use unleash_cli::{
    Cli, CliError, Commands, DamOperationWithPersistenceFailureError, DamReceiptMissingError,
    run_cli,
};
use unleash_client::ClientError;
use unleash_connectors::ConnectorError;
use unleash_platform::PlatformError;
use unleash_protocol::{
    CommandReceipt, ErrorCode, IpcError, ProtocolError, ReasonCode, ReceiptState,
};
use unleash_tui::TerminalLifecycleError;
use unleash_update::UpdateError;
use unleash_web::WebError;

mod op;

/// Code de sortie normalisé de la CLI (`F015`, contrat non interactif).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CliExit {
    /// Lecture réussie, ou acceptation explicite d'une commande (`state=accepted`).
    Success = 0,
    /// Usage/entrée invalide, protocole incompatible, ressource absente ou mode interactif absent.
    Usage = 2,
    /// Authentification ou autorisation refusée.
    Denied = 3,
    /// Conflit de révision, d'idempotence ou de lignée.
    Conflict = 4,
    /// Transport ou daemon indisponible.
    Unavailable = 5,
    /// Résultat métier échoué, rejeté ou bloqué.
    BusinessFailure = 6,
    /// Timeout client ou issue restant à inspecter par `command_id`.
    Unknown = 7,
    /// Ressource occupée, quota fournisseur, resynchronisation requise ou défaillance interne.
    Busy = 8,
}

impl From<CliExit> for ExitCode {
    fn from(code: CliExit) -> Self {
        Self::from(code as u8)
    }
}

/// Correspondance d'un refus IPC [`IpcError`] vers le code de sortie documenté (`F015`).
pub(crate) fn ipc_error_exit(refusal: &IpcError) -> CliExit {
    match refusal.code {
        ErrorCode::InvalidArgument
        | ErrorCode::NotFoundOrHidden
        | ErrorCode::ProtocolIncompatible => CliExit::Usage,
        ErrorCode::AuthenticationFailed | ErrorCode::CapabilityDenied | ErrorCode::ScopeDenied => {
            CliExit::Denied
        }
        ErrorCode::RevisionConflict | ErrorCode::IdempotencyConflict | ErrorCode::StaleFence => {
            CliExit::Conflict
        }
        ErrorCode::ContractViolation
            if refusal.reason_code == Some(ReasonCode::IdempotencyWindowExpired) =>
        {
            CliExit::Conflict
        }
        ErrorCode::BudgetExceeded
        | ErrorCode::IsolationUnavailable
        | ErrorCode::ContractViolation => CliExit::BusinessFailure,
        ErrorCode::ResourceBusy
        | ErrorCode::RateLimited
        | ErrorCode::ResyncRequired
        | ErrorCode::InternalFailure => CliExit::Busy,
        // `OutcomeUnknown` ou classe ajoutée après cette version du client.
        _ => CliExit::Unknown,
    }
}

/// Code de sortie d'un reçu observé selon son [`ReceiptState`].
pub(crate) fn receipt_state_exit(state: ReceiptState) -> CliExit {
    match state {
        ReceiptState::Accepted | ReceiptState::Completed => CliExit::Success,
        ReceiptState::Blocked | ReceiptState::Rejected => CliExit::BusinessFailure,
        // État inconnu de cette version du client.
        _ => CliExit::Unknown,
    }
}

fn success_exit(val: &Value) -> CliExit {
    let candidate = val.get("receipt").unwrap_or(val);
    if let Ok(receipt) = serde_json::from_value::<CommandReceipt>(candidate.clone()) {
        return receipt_state_exit(receipt.state);
    }
    CliExit::Success
}

const fn post_dispatch_or(command_sent: bool, default_exit: CliExit) -> CliExit {
    if command_sent {
        CliExit::Unknown
    } else {
        default_exit
    }
}

pub(crate) fn platform_error_exit(error: &PlatformError) -> CliExit {
    match error {
        PlatformError::ForbiddenDocumentationPath { .. }
        | PlatformError::InvalidPath { .. }
        | PlatformError::SocketPathTooLong { .. } => CliExit::Usage,
        PlatformError::PeerUidMismatch { .. } | PlatformError::PermissionDenied { .. } => {
            CliExit::Denied
        }
        _ => CliExit::Unavailable,
    }
}

fn protocol_error_exit(error: &ProtocolError, command_sent: bool) -> CliExit {
    match error {
        ProtocolError::ProtocolIncompatible { .. }
        | ProtocolError::FrameTooLarge { .. }
        | ProtocolError::DuplicateKey { .. }
        | ProtocolError::Validation(_) => CliExit::Usage,
        ProtocolError::UnexpectedEof | ProtocolError::Io(_) => {
            post_dispatch_or(command_sent, CliExit::Unavailable)
        }
        // `Json`, `Jcs` ou erreur protocolaire ajoutée ultérieurement.
        _ => post_dispatch_or(command_sent, CliExit::Busy),
    }
}

pub(crate) fn client_error_exit(error: &ClientError, command_sent: bool) -> CliExit {
    match error {
        ClientError::Remote(refusal) => ipc_error_exit(refusal),
        ClientError::Platform(platform) => platform_error_exit(platform),
        ClientError::Protocol(protocol) => protocol_error_exit(protocol, command_sent),
        ClientError::UploadTooLarge { .. } | ClientError::UnknownCommand { .. } => CliExit::Usage,
        ClientError::StaleLineageLocked { .. }
        | ClientError::LocalIdempotencyConflict { .. }
        | ClientError::AlreadyTerminal { .. } => CliExit::Conflict,
        ClientError::Timeout { .. } => CliExit::Unknown,
        ClientError::Disconnected { operation } if *operation == "CommandReceipt" => {
            CliExit::Unknown
        }
        ClientError::Disconnected { .. } | ClientError::Io(_) => {
            post_dispatch_or(command_sent, CliExit::Unavailable)
        }
        // `InvalidCorrelationStore`, `UnexpectedResponse`, `CorrelationMismatch`,
        // `MissingSnapshotWatermark` ou variante ajoutée ultérieurement.
        _ => post_dispatch_or(command_sent, CliExit::Busy),
    }
}

fn update_error_exit(error: &UpdateError) -> CliExit {
    match error {
        UpdateError::InvalidPublicKey(_)
        | UpdateError::InvalidDownloadConfig(_)
        | UpdateError::InvalidTargetPath(_)
        | UpdateError::TargetNotFound(_)
        | UpdateError::InsecureUrlRejected(_)
        | UpdateError::HttpStatus { status: 400 | 404 } => CliExit::Usage,
        UpdateError::SameVersionRejected { .. } | UpdateError::OrphanRollbackPresent { .. } => {
            CliExit::Conflict
        }
        UpdateError::HttpStatus { status: 401 | 403 } => CliExit::Denied,
        UpdateError::Io { source, .. } if source.kind() == std::io::ErrorKind::PermissionDenied => {
            CliExit::Denied
        }
        UpdateError::HttpStatus {
            status: 429 | 500..=599,
        }
        | UpdateError::Io { .. } => CliExit::Busy,
        UpdateError::InvalidManifest(_)
        | UpdateError::CanonicalizationFailed(_)
        | UpdateError::UnknownKeyId { .. }
        | UpdateError::InvalidSignatureEncoding(_)
        | UpdateError::InvalidSignature
        | UpdateError::DowngradeRejected { .. }
        | UpdateError::PrereleaseRejectedOnStable { .. }
        | UpdateError::ChannelMismatch { .. }
        | UpdateError::BelowMinCompatibleVersion { .. }
        | UpdateError::PlatformMismatch { .. }
        | UpdateError::HttpStatus { .. }
        | UpdateError::DownloadTooLarge { .. }
        | UpdateError::SizeMismatch { .. }
        | UpdateError::ChecksumMismatch { .. }
        | UpdateError::PostSwapVerificationFailedRolledBack { .. } => CliExit::BusinessFailure,
        UpdateError::PostSwapRollbackFailed { .. } => CliExit::Unknown,
        UpdateError::Transport(detail) => {
            let lower = detail.to_ascii_lowercase();
            if lower.contains("timed out") || lower.contains("timeout") {
                CliExit::Unknown
            } else {
                CliExit::Unavailable
            }
        }
    }
}

fn bootstrap_error_exit(error: &BootstrapError) -> CliExit {
    match error {
        BootstrapError::ConfigValidation { .. }
        | BootstrapError::InsufficientStorage { .. }
        | BootstrapError::TlsConfiguration { .. }
        | BootstrapError::AifmRejected {
            status: 400 | 404 | 405 | 413 | 415,
            ..
        } => CliExit::Usage,
        BootstrapError::DataRootUnavailable { .. }
        | BootstrapError::AifmUnavailable { .. }
        | BootstrapError::HttpTransport {
            timed_out: false, ..
        } => CliExit::Unavailable,
        BootstrapError::Platform(platform) => platform_error_exit(platform),
        BootstrapError::Client(client) => client_error_exit(client, false),
        BootstrapError::HttpTransport {
            timed_out: true, ..
        }
        | BootstrapError::UncertainStartState { .. } => CliExit::Unknown,
        BootstrapError::AifmRejected {
            status: 401 | 403, ..
        } => CliExit::Denied,
        BootstrapError::AifmRejected { .. }
        | BootstrapError::IntegrityViolation { .. }
        | BootstrapError::DaemonCommandRejected { .. } => CliExit::BusinessFailure,
        BootstrapError::AifmConflict { .. } | BootstrapError::StatePersistence { .. } => {
            CliExit::Conflict
        }
        BootstrapError::Io { source, .. } => match source.kind() {
            std::io::ErrorKind::NotFound => CliExit::Usage,
            std::io::ErrorKind::PermissionDenied => CliExit::Denied,
            _ => CliExit::Busy,
        },
        _ => CliExit::Busy,
    }
}

fn web_error_exit(error: &WebError) -> CliExit {
    match error {
        WebError::Config(_) | WebError::Tls(_) => CliExit::Usage,
        WebError::Platform(platform) => platform_error_exit(platform),
        WebError::SecretFile { .. } | WebError::Auth(_) => CliExit::Denied,
        WebError::Bind { .. } => CliExit::Unavailable,
        WebError::Io(io) => match io.kind() {
            std::io::ErrorKind::NotFound => CliExit::Usage,
            std::io::ErrorKind::PermissionDenied => CliExit::Denied,
            _ => CliExit::Busy,
        },
        _ => CliExit::Busy,
    }
}

fn connector_error_exit(error: &ConnectorError) -> CliExit {
    match error {
        ConnectorError::InvalidConfiguration { .. }
        | ConnectorError::NotFound { .. }
        | ConnectorError::UnsupportedFormat { .. }
        | ConnectorError::PayloadTooLarge { .. } => CliExit::Usage,
        ConnectorError::Unauthorized { .. }
        | ConnectorError::ScopeDenied { .. }
        | ConnectorError::ReadOnlyGrant
        | ConnectorError::AccessRevoked { .. }
        | ConnectorError::AccessUnverified { .. }
        | ConnectorError::AppNotAuthorized { .. }
        | ConnectorError::AccountIdentityMismatch { .. } => CliExit::Denied,
        ConnectorError::RevisionConflict { .. } | ConnectorError::CursorExpired { .. } => {
            CliExit::Conflict
        }
        ConnectorError::TransportUnavailable { .. } => CliExit::Unavailable,
        ConnectorError::OutcomeUnknown { .. } => CliExit::Unknown,
        ConnectorError::ContractViolation { .. } => CliExit::BusinessFailure,
        _ => CliExit::Busy,
    }
}

fn cli_error_exit(error: &CliError) -> CliExit {
    match error {
        CliError::Platform(platform) => platform_error_exit(platform),
        CliError::Client(source) => client_error_exit(source, false),
        CliError::BackupReceiptMissing { source, .. }
        | CliError::TerminalReceiptMissing { source, .. }
        | CliError::ConfigurationReceiptMissing { source, .. } => client_error_exit(source, true),
        CliError::Update(source) => update_error_exit(source),
        CliError::Bootstrap(source) => bootstrap_error_exit(source),
        CliError::Web(source) => web_error_exit(source),
        CliError::DamReceiptMissing(_) => CliExit::Unknown,
        CliError::DamOperationWithPersistenceFailure(detail) => {
            connector_error_exit(&detail.primary)
        }
        CliError::Connector(source) => connector_error_exit(source),
        CliError::InvalidArgument(_)
        | CliError::Io(_)
        | CliError::Tui(TerminalLifecycleError::NotATty) => CliExit::Usage,
        // `CliError::Json`, `TerminalLifecycleError::Io` ou variante future.
        _ => CliExit::Busy,
    }
}

fn dam_receipt_missing_json(error: &CliError, detail: &DamReceiptMissingError) -> Value {
    let DamReceiptMissingError {
        operation,
        idempotency_key,
        grant_id,
        correlation_id,
        outcome_kind,
        outcome_status,
        evaluation_id,
        audit_ref,
        ledger_file,
        ..
    } = detail;
    let mut obj = json!({
        "error": error.to_string(),
        "code": "DamReceiptPersistenceFailed",
        "exit_code": CliExit::Unknown as u8,
        "retry_class": "never",
        "inspection_required": true,
        "remote_response_received": true,
        "local_persistence_confirmed": false,
        "operation": operation,
        "idempotency_key": idempotency_key,
        "grant_id": grant_id,
        "correlation_id": correlation_id,
        "outcome_kind": outcome_kind,
        "outcome_status": outcome_status,
        "ledger_file": ledger_file,
        "inspection_hint": format!(
            "Inspecter le registre local ({}) et l'état DAM via idempotency_key={idempotency_key} et correlation_id={correlation_id} ; ne jamais répéter aveuglément une commande dont l'effet distant a pu être appliqué.",
            ledger_file.display()
        ),
    });
    if let Some(fields) = obj.as_object_mut() {
        if let Some(eval_id) = evaluation_id {
            fields.insert("evaluation_id".into(), json!(eval_id));
        }
        if let Some(ref_id) = audit_ref {
            fields.insert("audit_ref".into(), json!(ref_id));
        }
    }
    obj
}

fn dam_double_failure_json(
    error: &CliError,
    detail: &DamOperationWithPersistenceFailureError,
) -> Value {
    let DamOperationWithPersistenceFailureError {
        operation,
        idempotency_key,
        grant_id,
        ledger_file,
        primary,
        persistence_error,
    } = detail;
    json!({
        "error": error.to_string(),
        "code": "DamOperationAndPersistenceFailed",
        "exit_code": connector_error_exit(primary) as u8,
        "retry_class": "never",
        "inspection_required": true,
        "local_persistence_confirmed": false,
        "primary_error": primary.to_string(),
        "local_persistence_error": persistence_error.to_string(),
        "operation": operation,
        "idempotency_key": idempotency_key,
        "grant_id": grant_id,
        "ledger_file": ledger_file,
        "inspection_hint": format!(
            "Inspecter le registre local ({}) et l'état DAM via idempotency_key={idempotency_key} après l'erreur primaire ; ne jamais répéter aveuglément sans réconciliation préalable.",
            ledger_file.display()
        ),
    })
}

fn extract_client_error(error: &CliError) -> Option<&ClientError> {
    match error {
        CliError::Client(source) | CliError::Bootstrap(BootstrapError::Client(source)) => {
            Some(source)
        }
        CliError::DevSeed(dev_seed) => dev_seed.client_error(),
        CliError::BackupReceiptMissing { source, .. }
        | CliError::TerminalReceiptMissing { source, .. }
        | CliError::ConfigurationReceiptMissing { source, .. } => Some(source.as_ref()),
        _ => None,
    }
}

fn error_json(error: &CliError) -> Value {
    let mut payload = match error {
        CliError::BackupReceiptMissing {
            backup_id,
            command_id,
            authority_generation,
            ..
        } => json!({
            "error": error.to_string(),
            "backup_id": backup_id,
            "command_id": command_id,
            "authority_generation": authority_generation,
        }),
        CliError::TerminalReceiptMissing {
            terminal_id,
            project_id,
            command_id,
            authority_generation,
            ..
        } => json!({
            "error": error.to_string(),
            "project_id": project_id,
            "terminal_id": terminal_id,
            "command_id": command_id,
            "authority_generation": authority_generation,
        }),
        CliError::ConfigurationReceiptMissing {
            aggregate_id,
            command_id,
            authority_generation,
            ..
        } => json!({
            "error": error.to_string(),
            "aggregate_id": aggregate_id,
            "command_id": command_id,
            "authority_generation": authority_generation,
        }),
        CliError::DevSeed(DevSeedError::Step {
            step,
            operation,
            command_id,
            ..
        }) => json!({
            "error": error.to_string(),
            "step": step,
            "operation": operation,
            "command_id": command_id,
        }),
        CliError::Bootstrap(BootstrapError::AifmRejected {
            status,
            code,
            retryable,
            retry_after_secs,
        }) => json!({
            "error": error.to_string(),
            "http_status": status,
            "aifm_code": code,
            "retryable": retryable,
            "retry_after_secs": retry_after_secs,
        }),
        CliError::Bootstrap(BootstrapError::AifmConflict { status, code, .. }) => json!({
            "error": error.to_string(),
            "http_status": status,
            "aifm_code": code,
        }),
        CliError::Bootstrap(BootstrapError::AifmUnavailable {
            attempts,
            last_status,
            code,
            ..
        }) => json!({
            "error": error.to_string(),
            "attempts": attempts,
            "http_status": last_status,
            "aifm_code": code,
        }),
        CliError::Bootstrap(BootstrapError::UncertainStartState { stage, reason }) => json!({
            "error": error.to_string(),
            "stage": stage,
            "reason": reason,
        }),
        CliError::DamReceiptMissing(detail) => dam_receipt_missing_json(error, detail),
        CliError::DamOperationWithPersistenceFailure(detail) => {
            dam_double_failure_json(error, detail)
        }
        _ => json!({ "error": error.to_string() }),
    };
    if let (Some(ClientError::Remote(remote)), Some(fields)) =
        (extract_client_error(error), payload.as_object_mut())
    {
        fields.insert("code".into(), json!(remote.code));
        fields.insert("reason_code".into(), json!(remote.reason_code));
        fields.insert("retry_class".into(), json!(remote.retry_class));
    }
    payload
}

fn auto_entrypoint_exit(persistent_ui: bool, mission: bool) -> Option<CliExit> {
    if mission {
        let _ = writeln!(
            std::io::stderr().lock(),
            "AI-Guard mission requires an explicit worker run or worker resume with --aifm-config"
        );
        return Some(CliExit::Usage);
    }
    if persistent_ui {
        return None;
    }
    let _ = Cli::command().print_help();
    let _ = writeln!(std::io::stdout().lock());
    Some(CliExit::Success)
}

fn parse_cli_matches() -> Result<clap::ArgMatches, ExitCode> {
    let argv: Vec<_> = std::env::args_os().collect();
    match op::with_subcommand(Cli::command()).try_get_matches_from(&argv) {
        Ok(arguments) => Ok(arguments),
        Err(error) => {
            let mut first = true;
            let mut skip = false;
            let structured = argv.iter().skip(1).take_while(|a| *a != "--").any(|arg| {
                if skip {
                    skip = false;
                    return false;
                }
                if arg == "--json" {
                    return true;
                }
                if first {
                    if arg == "--socket" || arg == "--timeout-ms" {
                        skip = true;
                    } else if !arg.to_string_lossy().starts_with('-') {
                        first = false;
                        return arg == "op";
                    }
                }
                false
            });
            if error.exit_code() != 2 || !structured {
                error.exit();
            }
            let diagnostic = json!({
                "code": "InvalidArgument",
                "exit_code": CliExit::Usage as u8,
                "retry_class": "never",
                "reason_code": null,
                "error": error.to_string()
            });
            let _ = writeln!(std::io::stderr().lock(), "{diagnostic}");
            Err(CliExit::Usage.into())
        }
    }
}

fn write_cli_success_output(cli: &Cli, val: &Value, emit_json: bool) -> Result<(), ExitCode> {
    let mut out = std::io::stdout().lock();
    let is_runtime = matches!(cli.command, Commands::Runtime { .. });
    let write_result = if !emit_json
        && let Commands::Provider { action } = &cli.command
        && let Some(human) = unleash_cli::provider::render_provider_human(action, val)
    {
        writeln!(out, "{human}")
    } else if is_runtime && (emit_json || unleash_platform::logging::is_json_log_format_env()) {
        // RBH-011 / M296 §164 : une seule ligne JSON compacte pour les sous-commandes runtime.
        let rendered = serde_json::to_string(val).unwrap_or_else(|_| "{}".to_owned());
        writeln!(out, "{rendered}")
    } else {
        let rendered = serde_json::to_string_pretty(val).unwrap_or_else(|_| "{}".to_owned());
        writeln!(out, "{rendered}")
    };
    if let Err(error) = write_result.and_then(|()| out.flush())
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        let mut err = std::io::stderr().lock();
        if emit_json {
            let diagnostic = json!({
                "code": "InternalFailure",
                "error": format!("Écriture de la sortie impossible : {error}"),
                "exit_code": CliExit::Busy as u8,
                "retry_class": "never"
            });
            let _ = writeln!(err, "{diagnostic}");
        } else {
            let _ = writeln!(err, "Écriture de la sortie impossible : {error}");
        }
        return Err(CliExit::Busy.into());
    }
    Ok(())
}

fn init_cli_tracing(cli: &Cli, is_runtime_ndjson: bool) {
    match &cli.command {
        Commands::Web { .. } => {
            unleash_platform::logging::init_service_tracing(
                "unleash-web",
                unleash_platform::logging::LogLevel::Info,
                !cli.json,
            );
        }
        Commands::AutoEntrypoint
        | Commands::Worker {
            action:
                unleash_cli::WorkerCommand::PersistentUi(_) | unleash_cli::WorkerCommand::Mission(_),
        } => {
            unleash_platform::logging::init_service_tracing(
                "unleash-worker",
                unleash_platform::logging::LogLevel::Info,
                !cli.json,
            );
        }
        Commands::Runtime { .. } => {
            // RBH-011 : les initContainers K8s (`UNLEASH_LOG_FORMAT=json`, sans `--json`)
            // émettent un événement NDJSON canonique OVPT via tracing sur stdout ; `--json`
            // garde stdout dédié à la charge JSON compacte (logs sur stderr).
            unleash_platform::logging::init_service_tracing(
                "unleash-runtime",
                if is_runtime_ndjson {
                    unleash_platform::logging::LogLevel::Info
                } else {
                    unleash_platform::logging::LogLevel::Warn
                },
                is_runtime_ndjson,
            );
        }
        Commands::Tui { .. } => {
            unleash_platform::logging::init_stderr_tracing_if_env_set();
        }
        _ => {
            unleash_platform::logging::init_service_tracing(
                "unleash-cli",
                unleash_platform::logging::LogLevel::Warn,
                false,
            );
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let mut arguments = match parse_cli_matches() {
        Ok(arguments) => arguments,
        Err(code) => return code,
    };
    if arguments.subcommand_name() == Some("op") {
        unleash_platform::logging::init_stderr_tracing(unleash_platform::logging::LogLevel::Warn);
        if let Some(code) = op::delegate(&mut arguments).await {
            return code;
        }
    }
    let cli = Cli::from_arg_matches_mut(&mut arguments).unwrap_or_else(|error| error.exit());
    if matches!(cli.command, Commands::AutoEntrypoint)
        && let Some(exit) = auto_entrypoint_exit(
            unleash_cli::persistent_ui::is_persistent_confined_ui_env_enabled(),
            std::env::var_os("AIGUARD_EXECUTION_MODE").is_some(),
        )
    {
        return exit.into();
    }
    let is_long_running_service = matches!(
        &cli.command,
        Commands::Web { .. }
            | Commands::AutoEntrypoint
            | Commands::Worker {
                action: unleash_cli::WorkerCommand::PersistentUi(_)
                    | unleash_cli::WorkerCommand::Mission(_),
            }
    );
    let is_runtime_ndjson = matches!(&cli.command, Commands::Runtime { .. })
        && !cli.json
        && unleash_platform::logging::is_json_log_format_env();
    init_cli_tracing(&cli, is_runtime_ndjson);
    let emit_json = cli.json;
    match run_cli(&cli).await {
        Ok(val) => {
            if is_runtime_ndjson {
                let summary = serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_owned());
                let status = val
                    .get("status")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("ok");
                tracing::info!(status = status, summary = %summary, "runtime.command.completed");
            } else if ((!matches!(cli.command, Commands::Tui { .. }) && !is_long_running_service)
                || emit_json)
                && let Err(code) = write_cli_success_output(&cli, &val, emit_json)
            {
                return code;
            }
            success_exit(&val).into()
        }
        Err(err) => {
            if (is_long_running_service || is_runtime_ndjson)
                && !emit_json
                && unleash_platform::logging::is_json_log_format_env()
            {
                tracing::error!(
                    error_code = if is_runtime_ndjson {
                        "RUNTIME_COMMAND_ERROR"
                    } else {
                        "SERVICE_RUNTIME_ERROR"
                    },
                    error = %err,
                    "service.exited_with_error"
                );
            } else {
                let mut err_out = std::io::stderr().lock();
                if emit_json {
                    let payload = error_json(&err);
                    let _ = writeln!(err_out, "{payload}");
                } else {
                    let _ = writeln!(err_out, "{err}");
                }
            }
            cli_error_exit(&err).into()
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use unleash_domain::{
        AuthorityGeneration, CommandId, ProjectId, ReceiptId, Revision, Sequence, StreamId,
    };
    use unleash_protocol::{EventCursor, RetryClass};
    use uuid::Uuid;

    #[test]
    fn auto_entrypoint_never_counts_help_as_a_mission() {
        assert_eq!(auto_entrypoint_exit(false, false), Some(CliExit::Success));
        assert_eq!(auto_entrypoint_exit(true, false), None);
        assert_eq!(auto_entrypoint_exit(false, true), Some(CliExit::Usage));
        assert_eq!(auto_entrypoint_exit(true, true), Some(CliExit::Usage));
    }

    fn ipc_err(code: ErrorCode, reason_code: Option<ReasonCode>) -> IpcError {
        IpcError::new(code, reason_code, "refus fixture", RetryClass::Never)
    }

    fn sample_receipt(state: ReceiptState) -> CommandReceipt {
        let stream_id = StreamId::from_uuid(Uuid::from_u128(4));
        CommandReceipt {
            receipt_id: ReceiptId::from_uuid(Uuid::from_u128(1)),
            command_id: CommandId::from_uuid(Uuid::from_u128(2)),
            accepted_at: "2026-11-30T12:00:00Z".parse().unwrap(),
            aggregate_id: Uuid::from_u128(3),
            new_revision: Revision::new(1),
            operation_id: None,
            state,
            event_cursor: EventCursor::new(stream_id, Sequence::new(1)),
            result_ref: None,
        }
    }

    fn assert_exit(err: &CliError, expected: CliExit) {
        assert_eq!(cli_error_exit(err), expected, "pour {err:?}");
    }

    // T-F015-008 / AC-F015-008 / REQ-CLI-008 : correspondance exacte des codes 0, 2..=8.
    #[test]
    fn f015_ipc_error_mapping_covers_all_common_error_codes() {
        let cases = [
            (ErrorCode::InvalidArgument, None, CliExit::Usage),
            (ErrorCode::ProtocolIncompatible, None, CliExit::Usage),
            (ErrorCode::NotFoundOrHidden, None, CliExit::Usage),
            (ErrorCode::AuthenticationFailed, None, CliExit::Denied),
            (ErrorCode::CapabilityDenied, None, CliExit::Denied),
            (ErrorCode::ScopeDenied, None, CliExit::Denied),
            (ErrorCode::RevisionConflict, None, CliExit::Conflict),
            (ErrorCode::IdempotencyConflict, None, CliExit::Conflict),
            (ErrorCode::StaleFence, None, CliExit::Conflict),
            (
                ErrorCode::ContractViolation,
                Some(ReasonCode::IdempotencyWindowExpired),
                CliExit::Conflict,
            ),
            (
                ErrorCode::ContractViolation,
                Some(ReasonCode::DoneNotMet),
                CliExit::BusinessFailure,
            ),
            (ErrorCode::ContractViolation, None, CliExit::BusinessFailure),
            (ErrorCode::BudgetExceeded, None, CliExit::BusinessFailure),
            (
                ErrorCode::IsolationUnavailable,
                None,
                CliExit::BusinessFailure,
            ),
            (ErrorCode::OutcomeUnknown, None, CliExit::Unknown),
            (ErrorCode::ResourceBusy, None, CliExit::Busy),
            (
                ErrorCode::ResourceBusy,
                Some(ReasonCode::Backpressure),
                CliExit::Busy,
            ),
            (ErrorCode::RateLimited, None, CliExit::Busy),
            (ErrorCode::ResyncRequired, None, CliExit::Busy),
            (ErrorCode::InternalFailure, None, CliExit::Busy),
        ];
        for (code, reason, expected) in cases {
            assert_eq!(
                ipc_error_exit(&ipc_err(code, reason)),
                expected,
                "code {code:?} / reason {reason:?}"
            );
            assert_exit(
                &CliError::Client(ClientError::Remote(ipc_err(code, reason))),
                expected,
            );
        }
    }

    #[test]
    fn f015_receipt_state_mapping_distinguishes_acceptance_from_rejection() {
        for (state, expected) in [
            (ReceiptState::Accepted, CliExit::Success),
            (ReceiptState::Completed, CliExit::Success),
            (ReceiptState::Blocked, CliExit::BusinessFailure),
            (ReceiptState::Rejected, CliExit::BusinessFailure),
        ] {
            let value = serde_json::to_value(sample_receipt(state)).unwrap();
            assert_eq!(success_exit(&value), expected);
            assert_eq!(
                success_exit(&json!({
                    "authority_generation": Uuid::from_u128(10),
                    "receipt": value,
                })),
                expected
            );
        }
        let non_receipt = json!({ "mode": "ready", "state": "rejected" });
        assert_eq!(success_exit(&non_receipt), CliExit::Success);
    }

    #[test]
    fn f015_local_platform_and_client_errors_map_to_documented_codes() {
        let command_id = CommandId::from_uuid(Uuid::from_u128(0xC01));
        let pinned_generation = AuthorityGeneration::from_uuid(Uuid::from_u128(0xA01));
        let file_absent = std::io::Error::new(std::io::ErrorKind::NotFound, "absent");
        let tty_io = TerminalLifecycleError::Io(std::io::Error::other("tty"));
        let json_err = serde_json::from_str::<Value>("{").unwrap_err();
        let forbidden = PlatformError::ForbiddenDocumentationPath {
            path: String::from(".claude/secret"),
        };
        let peer_mismatch = PlatformError::PeerUidMismatch {
            expected_uid: 1000,
            actual_uid: 1001,
        };
        let sock_absent = std::io::Error::new(std::io::ErrorKind::NotFound, "socket absent");
        let v1 = ProtocolError::ProtocolIncompatible {
            version: String::from("unleash.ipc.v1"),
        };
        let corrupt = ClientError::InvalidCorrelationStore {
            reason: String::from("corrompu"),
        };

        assert_exit(
            &CliError::InvalidArgument(String::from("invalide")),
            CliExit::Usage,
        );
        assert_exit(&CliError::Io(file_absent), CliExit::Usage);
        assert_exit(
            &CliError::Tui(TerminalLifecycleError::NotATty),
            CliExit::Usage,
        );
        assert_exit(&CliError::Tui(tty_io), CliExit::Busy);
        assert_exit(&CliError::Json(json_err), CliExit::Busy);
        assert_exit(&CliError::Platform(forbidden), CliExit::Usage);
        assert_exit(&CliError::Platform(peer_mismatch), CliExit::Denied);
        assert_exit(
            &CliError::Platform(PlatformError::RuntimeRootUnavailable {
                root: String::from("/run/user/1000"),
                rendezvous_dir: String::from("/run/user/1000/unleash"),
                reason: String::from("absent"),
                remediation: String::from("loginctl"),
            }),
            CliExit::Unavailable,
        );
        assert_exit(
            &CliError::Client(ClientError::Io(sock_absent)),
            CliExit::Unavailable,
        );
        assert_exit(
            &CliError::Client(ClientError::Disconnected {
                operation: "HelloResponse",
            }),
            CliExit::Unavailable,
        );
        assert_exit(
            &CliError::Client(ClientError::Disconnected {
                operation: "CommandReceipt",
            }),
            CliExit::Unknown,
        );
        assert_exit(
            &CliError::Client(ClientError::Timeout {
                operation: "QueryResponse",
                timeout_ms: 500,
            }),
            CliExit::Unknown,
        );
        assert_exit(&CliError::Client(ClientError::Protocol(v1)), CliExit::Usage);
        assert_exit(
            &CliError::Client(ClientError::StaleLineageLocked {
                command_id,
                pinned_generation,
            }),
            CliExit::Conflict,
        );
        assert_exit(
            &CliError::Client(ClientError::LocalIdempotencyConflict { command_id }),
            CliExit::Conflict,
        );
        assert_exit(
            &CliError::Client(ClientError::UploadTooLarge {
                length: 11_000_000,
                max: 10_485_760,
            }),
            CliExit::Usage,
        );
        assert_exit(&CliError::Client(corrupt), CliExit::Busy);
    }

    #[test]
    fn f015_receipt_missing_errors_preserve_remote_code_or_report_unknown() {
        let command_id = CommandId::from_uuid(Uuid::from_u128(0xC01));
        let authority_generation = AuthorityGeneration::from_uuid(Uuid::from_u128(0xA01));
        let project_id = ProjectId::from_uuid(Uuid::from_u128(0xB01));

        assert_exit(
            &CliError::BackupReceiptMissing {
                backup_id: Uuid::from_u128(1),
                command_id,
                authority_generation,
                source: Box::new(ClientError::Disconnected {
                    operation: "CommandEnvelope",
                }),
            },
            CliExit::Unknown,
        );
        assert_exit(
            &CliError::TerminalReceiptMissing {
                terminal_id: Uuid::from_u128(2),
                project_id,
                command_id,
                authority_generation,
                source: Box::new(ClientError::Timeout {
                    operation: "CommandReceipt",
                    timeout_ms: 1000,
                }),
            },
            CliExit::Unknown,
        );
        assert_exit(
            &CliError::ConfigurationReceiptMissing {
                aggregate_id: Uuid::from_u128(3),
                command_id,
                authority_generation,
                source: Box::new(ClientError::Remote(ipc_err(
                    ErrorCode::OutcomeUnknown,
                    Some(ReasonCode::UnresolvedEffect),
                ))),
            },
            CliExit::Unknown,
        );
        assert_exit(
            &CliError::BackupReceiptMissing {
                backup_id: Uuid::from_u128(1),
                command_id,
                authority_generation,
                source: Box::new(ClientError::Remote(ipc_err(
                    ErrorCode::CapabilityDenied,
                    None,
                ))),
            },
            CliExit::Denied,
        );
        assert_exit(
            &CliError::BackupReceiptMissing {
                backup_id: Uuid::from_u128(1),
                command_id,
                authority_generation,
                source: Box::new(ClientError::Remote(ipc_err(
                    ErrorCode::RevisionConflict,
                    None,
                ))),
            },
            CliExit::Conflict,
        );
        let backup_payload = error_json(&CliError::BackupReceiptMissing {
            backup_id: Uuid::from_u128(1),
            command_id,
            authority_generation,
            source: Box::new(ClientError::Disconnected {
                operation: "CommandReceipt",
            }),
        });
        assert_eq!(
            backup_payload.get("backup_id"),
            Some(&json!(Uuid::from_u128(1)))
        );
        assert_eq!(backup_payload.get("command_id"), Some(&json!(command_id)));
        assert_eq!(
            backup_payload.get("authority_generation"),
            Some(&json!(authority_generation))
        );
    }

    #[test]
    fn f015_update_errors_map_to_documented_exit_codes_never_1() {
        let cases: Vec<(UpdateError, CliExit)> = vec![
            (UpdateError::InvalidPublicKey("bad".into()), CliExit::Usage),
            (
                UpdateError::InsecureUrlRejected("http://example.com".into()),
                CliExit::Usage,
            ),
            (
                UpdateError::TargetNotFound(std::path::PathBuf::from("/tmp/missing")),
                CliExit::Usage,
            ),
            (
                UpdateError::SameVersionRejected {
                    version: semver::Version::new(0, 2, 0),
                },
                CliExit::Conflict,
            ),
            (
                UpdateError::OrphanRollbackPresent {
                    backup_paths: vec![std::path::PathBuf::from("/tmp/a.rollback.1")],
                },
                CliExit::Conflict,
            ),
            (UpdateError::HttpStatus { status: 403 }, CliExit::Denied),
            (UpdateError::HttpStatus { status: 404 }, CliExit::Usage),
            (UpdateError::HttpStatus { status: 503 }, CliExit::Busy),
            (UpdateError::InvalidSignature, CliExit::BusinessFailure),
            (
                UpdateError::DowngradeRejected {
                    current: semver::Version::new(0, 3, 0),
                    candidate: semver::Version::new(0, 2, 0),
                },
                CliExit::BusinessFailure,
            ),
            (
                UpdateError::PostSwapVerificationFailedRolledBack {
                    reason: "check failed".into(),
                },
                CliExit::BusinessFailure,
            ),
            (
                UpdateError::PostSwapRollbackFailed {
                    verification_reason: "check".into(),
                    rollback_error: "io".into(),
                    backup_path: std::path::PathBuf::from("/tmp/b.rollback.1"),
                },
                CliExit::Unknown,
            ),
            (
                UpdateError::Transport("request timed out".into()),
                CliExit::Unknown,
            ),
            (
                UpdateError::Transport("connection refused".into()),
                CliExit::Unavailable,
            ),
            (
                UpdateError::Io {
                    operation: "stat_target_bin",
                    source: std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "permission denied",
                    ),
                },
                CliExit::Denied,
            ),
            (
                UpdateError::Io {
                    operation: "write",
                    source: std::io::Error::other("disk"),
                },
                CliExit::Busy,
            ),
        ];
        for (err, expected) in cases {
            assert_ne!(expected as u8, 1);
            assert_exit(&CliError::Update(err), expected);
        }
    }

    #[test]
    fn f015_bootstrap_errors_map_to_documented_exit_codes_never_1() {
        let cases: Vec<(BootstrapError, CliExit)> = vec![
            (
                BootstrapError::ConfigValidation {
                    reason: "bad url".into(),
                },
                CliExit::Usage,
            ),
            (
                BootstrapError::InsufficientStorage {
                    path: "/data".into(),
                    available_bytes: 10,
                    required_bytes: 100,
                },
                CliExit::Usage,
            ),
            (
                BootstrapError::DataRootUnavailable {
                    path: "/data".into(),
                    reason: "ro".into(),
                },
                CliExit::Unavailable,
            ),
            (
                BootstrapError::TlsConfiguration {
                    reason: "bad ca".into(),
                },
                CliExit::Usage,
            ),
            (
                BootstrapError::HttpTransport {
                    operation: "acknowledge",
                    timed_out: true,
                    reason: "eof".into(),
                },
                CliExit::Unknown,
            ),
            (
                BootstrapError::HttpTransport {
                    operation: "fetch",
                    timed_out: false,
                    reason: "connect".into(),
                },
                CliExit::Unavailable,
            ),
            (
                BootstrapError::AifmRejected {
                    status: 403,
                    code: "MISSION_NOT_ADMITTED".into(),
                    retryable: false,
                    retry_after_secs: None,
                },
                CliExit::Denied,
            ),
            (
                BootstrapError::AifmRejected {
                    status: 400,
                    code: "INVALID_REQUEST".into(),
                    retryable: false,
                    retry_after_secs: None,
                },
                CliExit::Usage,
            ),
            (
                BootstrapError::AifmConflict {
                    status: 409,
                    code: "ACKNOWLEDGEMENT_CONFLICT".into(),
                    reason: "conflict".into(),
                },
                CliExit::Conflict,
            ),
            (
                BootstrapError::AifmUnavailable {
                    attempts: 4,
                    last_status: Some(503),
                    code: Some("MISSION_UNAVAILABLE".into()),
                    reason: "503".into(),
                },
                CliExit::Unavailable,
            ),
            (
                BootstrapError::IntegrityViolation {
                    reason: "digest".into(),
                },
                CliExit::BusinessFailure,
            ),
            (
                BootstrapError::StatePersistence {
                    path: "/tmp/s".into(),
                    reason: "mismatch".into(),
                },
                CliExit::Conflict,
            ),
        ];
        for (err, expected) in cases {
            assert_ne!(expected as u8, 1);
            assert_exit(&CliError::Bootstrap(err), expected);
        }
    }

    #[test]
    fn f015_tranche2_bootstrap_uncertain_and_conflict_exit_codes() {
        let cases: Vec<(BootstrapError, CliExit)> = vec![
            (
                BootstrapError::UncertainStartState {
                    stage: "claiming".into(),
                    reason: "already_consumed".into(),
                },
                CliExit::Unknown,
            ),
            (
                BootstrapError::AifmConflict {
                    status: 409,
                    code: "START_CLAIM_CONFLICT".into(),
                    reason: "conflict".into(),
                },
                CliExit::Conflict,
            ),
            (
                BootstrapError::AifmConflict {
                    status: 409,
                    code: "REVIEW_REPORT_CONFLICT".into(),
                    reason: "conflict".into(),
                },
                CliExit::Conflict,
            ),
        ];
        for (err, expected) in cases {
            assert_exit(&CliError::Bootstrap(err), expected);
        }

        let uncertain_payload =
            error_json(&CliError::Bootstrap(BootstrapError::UncertainStartState {
                stage: "submitting".into(),
                reason: "network drop".into(),
            }));
        assert_eq!(uncertain_payload.get("stage"), Some(&json!("submitting")));
        assert_eq!(
            uncertain_payload.get("reason"),
            Some(&json!("network drop"))
        );

        for status in [
            "waiting_human_approval",
            "executed",
            "denied",
            "revoked",
            "paired",
            "completed",
        ] {
            assert_eq!(
                success_exit(&json!({ "status": status })),
                CliExit::Success,
                "statut {status} doit sortir avec 0"
            );
        }
        assert_exit(
            &CliError::Bootstrap(BootstrapError::UncertainStartState {
                stage: "dispatching".into(),
                reason: "tool proxy drop".into(),
            }),
            CliExit::Unknown,
        );
    }

    #[test]
    fn f015_adr27_web_errors_map_to_documented_exit_codes_never_1() {
        let cases: Vec<(WebError, CliExit)> = vec![
            (
                WebError::Config(String::from(
                    "auth_mode=none refusé hors loopback sans opt-in",
                )),
                CliExit::Usage,
            ),
            (
                WebError::Tls(String::from("certificat PEM invalide")),
                CliExit::Usage,
            ),
            (
                WebError::Platform(PlatformError::ForbiddenDocumentationPath {
                    path: String::from(".claude/web.toml"),
                }),
                CliExit::Usage,
            ),
            (
                WebError::SecretFile {
                    field: "password_hash_file",
                    reason: String::from("mode 0644"),
                },
                CliExit::Denied,
            ),
            (
                WebError::Auth(String::from("argon2 invalide")),
                CliExit::Denied,
            ),
            (
                WebError::Bind {
                    addr: "127.0.0.1:7432".parse().unwrap(),
                    source: std::io::Error::new(std::io::ErrorKind::AddrInUse, "address in use"),
                },
                CliExit::Unavailable,
            ),
            (WebError::Server(String::from("internal")), CliExit::Busy),
        ];
        for (err, expected) in cases {
            assert_ne!(expected as u8, 1);
            assert_exit(&CliError::Web(err), expected);
        }
    }

    #[test]
    fn barb2_188_dam_receipt_missing_maps_to_exit_7_and_structured_json() {
        let grant_id = Uuid::from_u128(0x1881);
        let ledger_file = std::path::PathBuf::from("/var/lib/unleash/dam-ledger.json");
        let executed_err = CliError::DamReceiptMissing(Box::new(DamReceiptMissingError {
            operation: "execute-grant",
            idempotency_key: "idem-01".to_owned(),
            grant_id: Some(grant_id),
            correlation_id: "corr-barb2-188-exec".to_owned(),
            outcome_kind: "executed",
            outcome_status: 201,
            evaluation_id: None,
            audit_ref: None,
            ledger_file: ledger_file.clone(),
            source: ConnectorError::InvalidConfiguration {
                reason: "échec de remplacement atomique du registre DAM".to_owned(),
            },
        }));
        assert_exit(&executed_err, CliExit::Unknown);
        assert_eq!(cli_error_exit(&executed_err) as u8, 7);
        let executed_display = executed_err.to_string();
        assert!(executed_display.contains(&grant_id.to_string()));
        assert!(!executed_display.contains("evaluation_id="));
        assert!(!executed_display.contains("audit_ref="));

        let payload = error_json(&executed_err);
        assert_eq!(payload.get("error"), Some(&json!(executed_err.to_string())));
        assert_eq!(
            payload.get("code"),
            Some(&json!("DamReceiptPersistenceFailed"))
        );
        assert_eq!(payload.get("exit_code"), Some(&json!(7)));
        assert_eq!(payload.get("retry_class"), Some(&json!("never")));
        assert_eq!(payload.get("inspection_required"), Some(&json!(true)));
        assert_eq!(payload.get("remote_response_received"), Some(&json!(true)));
        assert_eq!(
            payload.get("local_persistence_confirmed"),
            Some(&json!(false))
        );
        assert_eq!(payload.get("operation"), Some(&json!("execute-grant")));
        assert_eq!(payload.get("idempotency_key"), Some(&json!("idem-01")));
        assert_eq!(payload.get("grant_id"), Some(&json!(grant_id)));
        assert_eq!(
            payload.get("correlation_id"),
            Some(&json!("corr-barb2-188-exec"))
        );
        assert_eq!(payload.get("outcome_kind"), Some(&json!("executed")));
        assert_eq!(payload.get("outcome_status"), Some(&json!(201)));
        assert!(payload.get("evaluation_id").is_none());
        assert!(payload.get("audit_ref").is_none());
        assert_eq!(payload.get("ledger_file"), Some(&json!(ledger_file)));
        let hint = payload
            .get("inspection_hint")
            .and_then(Value::as_str)
            .expect("inspection_hint présent");
        assert!(hint.contains("idem-01"));
        assert!(hint.contains("corr-barb2-188-exec"));
        assert!(
            hint.to_ascii_lowercase()
                .contains("ne jamais répéter aveuglément")
        );

        let guard_err = CliError::DamReceiptMissing(Box::new(DamReceiptMissingError {
            operation: "reconcile-grant",
            idempotency_key: "idem-02".to_owned(),
            grant_id: None,
            correlation_id: "corr-barb2-188-409".to_owned(),
            outcome_kind: "guard_approval_required",
            outcome_status: 409,
            evaluation_id: Some("eval-188".to_owned()),
            audit_ref: Some("audit-188".to_owned()),
            ledger_file: ledger_file.clone(),
            source: ConnectorError::InvalidConfiguration {
                reason: "échec de création du fichier temporaire de registre DAM".to_owned(),
            },
        }));
        assert_exit(&guard_err, CliExit::Unknown);
        let guard_display = guard_err.to_string();
        assert!(guard_display.contains("eval-188"));
        assert!(guard_display.contains("audit-188"));
        assert!(!guard_display.contains("grant_id="));
        let guard_payload = error_json(&guard_err);
        assert_eq!(guard_payload.get("exit_code"), Some(&json!(7)));
        assert_eq!(
            guard_payload.get("outcome_kind"),
            Some(&json!("guard_approval_required"))
        );
        assert_eq!(guard_payload.get("outcome_status"), Some(&json!(409)));
        assert_eq!(guard_payload.get("evaluation_id"), Some(&json!("eval-188")));
        assert_eq!(guard_payload.get("audit_ref"), Some(&json!("audit-188")));
        assert_eq!(guard_payload.get("grant_id"), Some(&Value::Null));
    }

    #[test]
    fn barb2_188_dam_double_failure_preserves_primary_exit_code_and_structured_json() {
        let grant_id = Uuid::from_u128(0x1882);
        let ledger_file = std::path::PathBuf::from("/var/lib/unleash/dam-ledger.json");
        let cases: Vec<(ConnectorError, CliExit, u8)> = vec![
            (
                ConnectorError::ScopeDenied {
                    reason: "hors périmètre".to_owned(),
                },
                CliExit::Denied,
                3,
            ),
            (
                ConnectorError::ContractViolation {
                    reason: "signature invalide".to_owned(),
                },
                CliExit::BusinessFailure,
                6,
            ),
            (
                ConnectorError::OutcomeUnknown {
                    operation: "execute-grant".to_owned(),
                    reason: "timeout réseau".to_owned(),
                },
                CliExit::Unknown,
                7,
            ),
            (
                ConnectorError::TransportUnavailable {
                    reason: "connect refused".to_owned(),
                },
                CliExit::Unavailable,
                5,
            ),
            (
                ConnectorError::NotFound {
                    resource: "asset-42".to_owned(),
                },
                CliExit::Usage,
                2,
            ),
        ];

        for (primary, expected_exit, expected_code) in cases {
            let persistence_error = ConnectorError::InvalidConfiguration {
                reason: "échec de création du fichier temporaire de registre DAM".to_owned(),
            };
            let primary_str = primary.to_string();
            let persistence_str = persistence_error.to_string();
            let err = CliError::DamOperationWithPersistenceFailure(Box::new(
                DamOperationWithPersistenceFailureError {
                    operation: "execute-grant",
                    idempotency_key: "idem-double-fail".to_owned(),
                    grant_id: Some(grant_id),
                    ledger_file: ledger_file.clone(),
                    primary,
                    persistence_error,
                },
            ));
            assert_exit(&err, expected_exit);
            assert_eq!(cli_error_exit(&err) as u8, expected_code);
            assert!(err.to_string().contains(&grant_id.to_string()));

            let payload = error_json(&err);
            assert_eq!(payload.get("error"), Some(&json!(err.to_string())));
            assert_eq!(
                payload.get("code"),
                Some(&json!("DamOperationAndPersistenceFailed"))
            );
            assert_eq!(payload.get("exit_code"), Some(&json!(expected_code)));
            assert_eq!(payload.get("retry_class"), Some(&json!("never")));
            assert_eq!(payload.get("inspection_required"), Some(&json!(true)));
            assert_eq!(
                payload.get("local_persistence_confirmed"),
                Some(&json!(false))
            );
            assert_eq!(payload.get("primary_error"), Some(&json!(primary_str)));
            assert_eq!(
                payload.get("local_persistence_error"),
                Some(&json!(persistence_str))
            );
            assert_eq!(payload.get("operation"), Some(&json!("execute-grant")));
            assert_eq!(
                payload.get("idempotency_key"),
                Some(&json!("idem-double-fail"))
            );
            assert_eq!(payload.get("grant_id"), Some(&json!(grant_id)));
            assert_eq!(payload.get("ledger_file"), Some(&json!(ledger_file)));
            let hint = payload
                .get("inspection_hint")
                .and_then(Value::as_str)
                .expect("inspection_hint présent");
            assert!(hint.contains("idem-double-fail"));
            assert!(
                hint.to_ascii_lowercase()
                    .contains("ne jamais répéter aveuglément")
            );
        }
    }
}
