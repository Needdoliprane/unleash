// SPDX-License-Identifier: Apache-2.0
//! Commande optionnelle `unleash worker bootstrap --aifm-config <chemin>` (`ADR-24`).
//!
//! N'est invoquée que sur demande explicite de l'opérateur ou d'un Pod worker ; le fonctionnement
//! autonome par défaut d'`unleash` et d'`unleashd` reste inchangé à 100 %.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Args;
use serde_json::Value;
use unleash_aifm_bootstrap::{
    AifmBootstrapConfig, BootstrapError, BootstrapOptions, run_worker_bootstrap_with_options,
};
use unleash_platform::{SOCKET_FILENAME, assert_not_under_claude};

use crate::CliError;

/// Options CLI de `unleash worker bootstrap`.
#[derive(Debug, Clone, Args)]
pub struct WorkerBootstrapArgs {
    /// Chemin du fichier JSON de configuration d'amorçage worker AIFM (opt-in explicite).
    #[arg(long)]
    pub aifm_config: PathBuf,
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
    assert_not_under_claude(&args.aifm_config)?;
    let cfg = AifmBootstrapConfig::load_from_path(&args.aifm_config)?;

    if let Some(socket_path) = explicit_socket {
        validate_socket_matches_rendezvous(socket_path, &cfg.rendezvous_dir)?;
    }

    let options = BootstrapOptions {
        ipc_timeout: timeout,
        ..BootstrapOptions::default()
    };
    let outcome = run_worker_bootstrap_with_options(&cfg, options, current_unix_secs).await?;
    Ok(serde_json::to_value(&outcome)?)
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
