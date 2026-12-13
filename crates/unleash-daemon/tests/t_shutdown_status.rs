// SPDX-License-Identifier: Apache-2.0
//! REQ-CORE-007 — le succès du processus exige un arrêt confirmé et une copie finale réussie.

use std::process::ExitCode;
use unleash_domain::StopOutcome;
use unleash_store::persist_sync::AUTHORITY_DB_FILENAME;

#[path = "../src/shutdown_status.rs"]
mod shutdown_status;

#[test]
fn incomplete_or_missing_drain_is_not_clean() {
    use shutdown_status::drain_exit;
    assert_eq!(drain_exit(Some(StopOutcome::Complete)), ExitCode::SUCCESS);
    for outcome in [None, Some(StopOutcome::Partial), Some(StopOutcome::Unknown)] {
        assert_eq!(drain_exit(outcome), ExitCode::FAILURE);
    }
}

#[tokio::test]
async fn failed_final_copy_is_not_a_clean_exit() -> Result<(), Box<dyn std::error::Error>> {
    let root = unleash_testkit::local_test_dir("s")?;
    let data = root.path().to_path_buf();
    let volume = data.join("volume");
    rusqlite::Connection::open(data.join(AUTHORITY_DB_FILENAME))?
        .execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY);")?;
    std::fs::write(&volume, "destination indisponible")?;
    assert_eq!(
        shutdown_status::final_sync(data.clone(), volume.clone(), ExitCode::SUCCESS).await,
        ExitCode::FAILURE
    );
    std::fs::remove_file(&volume)?;
    for status in [ExitCode::FAILURE, ExitCode::SUCCESS] {
        assert_eq!(
            shutdown_status::final_sync(data.clone(), volume.clone(), status).await,
            status
        );
        assert!(volume.join("current").join(AUTHORITY_DB_FILENAME).is_file());
    }
    Ok(())
}
