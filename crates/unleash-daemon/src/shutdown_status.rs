// SPDX-License-Identifier: Apache-2.0
use std::path::PathBuf;
use std::process::ExitCode;
use unleash_domain::StopOutcome;
use unleash_store::persist_sync::{DEFAULT_RETAINED_GENERATIONS, sync_live_snapshot};

pub(super) fn drain_exit(outcome: Option<StopOutcome>) -> ExitCode {
    if outcome == Some(StopOutcome::Complete) {
        ExitCode::SUCCESS
    } else {
        tracing::error!(
            error_code = "DAEMON_DRAIN_INCOMPLETE",
            ?outcome,
            "Drainage du daemon incomplet ou non confirmé"
        );
        ExitCode::FAILURE
    }
}

pub(super) async fn final_sync(
    data_root: PathBuf,
    persist_dir: PathBuf,
    status: ExitCode,
) -> ExitCode {
    match tokio::task::spawn_blocking(move || {
        sync_live_snapshot(&data_root, &persist_dir, DEFAULT_RETAINED_GENERATIONS)
    })
    .await
    {
        Ok(Ok(outcome)) => {
            tracing::info!(
                generation = %outcome.generation_name,
                db_bytes = outcome.db_bytes,
                db_sha256 = %outcome.db_sha256,
                "Instantané SQLite final synchronisé atomiquement avant arrêt"
            );
            status
        }
        Ok(Err(err)) => {
            tracing::error!(
                error_code = "PERSIST_SYNC_FINAL_FAILED",
                %err,
                "Échec de synchronisation SQLite finale vers le volume persistant"
            );
            ExitCode::FAILURE
        }
        Err(err) => {
            tracing::error!(
                error_code = "PERSIST_SYNC_FINAL_ABORTED",
                %err,
                "Tâche de synchronisation SQLite finale interrompue"
            );
            ExitCode::FAILURE
        }
    }
}
