// SPDX-License-Identifier: Apache-2.0
//! Commandes opt-in `unleash worker {bootstrap,claim-start,run}` (`ADR-24`).
//!
//! Ne sont invoquées que sur demande explicite de l'opérateur ou d'un Pod worker ; le
//! fonctionnement autonome par défaut d'`unleash` et d'`unleashd` reste inchangé à 100 %.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Args;
use serde_json::Value;
use unleash_aifm_bootstrap::{
    AifmBootstrapConfig, BootstrapError, BootstrapOptions, ReviewReportInput, ReviewRunOptions,
    read_verified_review_report_file, resume_worker_review_with_options,
    run_worker_bootstrap_with_options, run_worker_claim_start_with_options,
    run_worker_pipeline_with_options, validate_git_revision_40,
};
use unleash_platform::{SOCKET_FILENAME, assert_not_under_claude};
use uuid::Uuid;

use crate::CliError;

/// Options CLI de `unleash worker bootstrap` et `unleash worker claim-start`.
#[derive(Debug, Clone, Args)]
pub struct WorkerBootstrapArgs {
    /// Chemin du fichier JSON de configuration d'amorçage worker AIFM (opt-in explicite).
    #[arg(long)]
    pub aifm_config: PathBuf,
}

/// Options CLI de `unleash worker run` (`claim-start` + `CreateRun`/`StartRun` + `review-report`).
#[derive(Debug, Clone, Args)]
pub struct WorkerRunArgs {
    /// Chemin du fichier JSON de configuration d'amorçage worker AIFM (opt-in explicite).
    #[arg(long)]
    pub aifm_config: PathBuf,
    /// Chemin optionnel du journal privé `0600` de revue (défaut : `<state_file_path>.review.json`).
    #[arg(long)]
    pub review_journal: Option<PathBuf>,
    /// Fichier UTF-8 contenant le rapport Markdown produit pour la revue.
    #[arg(
        long,
        required_unless_present = "resume_review",
        conflicts_with = "resume_review"
    )]
    pub review_report_file: Option<PathBuf>,
    /// Commit Git `[0-9a-f]{40}` examiné (contrôlé face à `review-context.source_commit`).
    #[arg(long, conflicts_with = "resume_review")]
    pub examined_commit: Option<String>,
    /// Identifiant UUID optionnel attendu pour `dispatch_operation_id`.
    #[arg(long)]
    pub expected_dispatch_operation_id: Option<Uuid>,
    /// Réconcilie un journal de revue existant via `/review-report/read` sans relancer la mission.
    #[arg(long, default_value_t = false)]
    pub resume_review: bool,
}

/// Exécute `unleash worker bootstrap --aifm-config <chemin>` sans démarrer de run métier.
///
/// # Errors
/// Retourne [`CliError::Bootstrap`] en cas d'erreur de validation, de réseau, d'intégrité,
/// d'incompatibilité `--socket` ou de refus AIFM/`unleashd`.
pub async fn run(
    args: &WorkerBootstrapArgs,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    let (cfg, options) = load_config_and_options(&args.aifm_config, explicit_socket, timeout)?;
    let outcome = run_worker_bootstrap_with_options(&cfg, options, current_unix_secs).await?;
    Ok(serde_json::to_value(&outcome)?)
}

/// Exécute `unleash worker claim-start --aifm-config <chemin>` (at-most-once + `CreateRun`/`StartRun` épinglé).
///
/// # Errors
/// Retourne [`CliError::Bootstrap`] en cas d'échec de prévol, d'état incertain (`claiming`/
/// `starting`/`finished`/`already_consumed`) ou de refus AIFM/`unleashd`.
pub async fn run_claim_start(
    args: &WorkerBootstrapArgs,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    let (cfg, options) = load_config_and_options(&args.aifm_config, explicit_socket, timeout)?;
    let outcome = run_worker_claim_start_with_options(&cfg, options, current_unix_secs).await?;
    Ok(serde_json::to_value(&outcome)?)
}

/// Exécute `unleash worker run` ou `unleash worker run --resume-review`.
///
/// # Errors
/// Retourne [`CliError::Bootstrap`] en cas d'argument ou fichier de rapport invalide, d'état
/// incertain, de divergence de commit ou de rejet/conflit AIFM/`unleashd`.
pub async fn run_pipeline(
    args: &WorkerRunArgs,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    let (cfg, bootstrap_options) =
        load_config_and_options(&args.aifm_config, explicit_socket, timeout)?;
    if let Some(ref journal_path) = args.review_journal {
        assert_not_under_claude(journal_path)?;
    }

    let review_options = ReviewRunOptions {
        bootstrap: bootstrap_options,
        review_journal_path: args.review_journal.clone(),
        expected_dispatch_operation_id: args.expected_dispatch_operation_id,
    };

    if args.resume_review {
        let outcome =
            resume_worker_review_with_options(&cfg, review_options, current_unix_secs).await?;
        return Ok(serde_json::to_value(&outcome)?);
    }

    if let Some(ref examined) = args.examined_commit {
        validate_git_revision_40(examined).map_err(|reason| {
            CliError::Bootstrap(BootstrapError::ConfigValidation {
                reason: format!("--examined-commit invalide : {reason}"),
            })
        })?;
    }
    let report_path = args.review_report_file.as_deref().ok_or_else(|| {
        CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: String::from("--review-report-file est requis hors --resume-review"),
        })
    })?;
    let report_markdown = read_verified_review_report_file(report_path)?;
    let examined_commit = args.examined_commit.clone();

    let outcome = run_worker_pipeline_with_options(
        &cfg,
        review_options,
        |context| {
            Ok(ReviewReportInput {
                source_commit: examined_commit.unwrap_or_else(|| context.source_commit.clone()),
                report_markdown,
            })
        },
        current_unix_secs,
    )
    .await?;
    Ok(serde_json::to_value(&outcome)?)
}

fn load_config_and_options(
    aifm_config: &Path,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<(AifmBootstrapConfig, BootstrapOptions), CliError> {
    assert_not_under_claude(aifm_config)?;
    let cfg = AifmBootstrapConfig::load_from_path(aifm_config)?;
    if let Some(socket_path) = explicit_socket {
        validate_socket_matches_rendezvous(socket_path, &cfg.rendezvous_dir)?;
    }
    let options = BootstrapOptions {
        ipc_timeout: timeout,
        ..BootstrapOptions::default()
    };
    Ok((cfg, options))
}

fn validate_socket_matches_rendezvous(
    socket_path: &Path,
    rendezvous_dir: &Path,
) -> Result<(), CliError> {
    assert_not_under_claude(socket_path)?;
    if socket_path.file_name() != Some(OsStr::new(SOCKET_FILENAME)) {
        return Err(CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!(
                "--socket doit viser '{SOCKET_FILENAME}' dans rendezvous_dir, reçu '{}'",
                socket_path.display()
            ),
        }));
    }
    let Some(parent) = socket_path.parent() else {
        return Err(CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: String::from("--socket sans répertoire parent"),
        }));
    };
    let canon_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let canon_rdv =
        std::fs::canonicalize(rendezvous_dir).unwrap_or_else(|_| rendezvous_dir.to_path_buf());
    if canon_parent != canon_rdv {
        return Err(CliError::Bootstrap(BootstrapError::ConfigValidation {
            reason: format!(
                "--socket ('{}') diffère de rendezvous_dir ('{}')",
                socket_path.display(),
                rendezvous_dir.display()
            ),
        }));
    }
    Ok(())
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
