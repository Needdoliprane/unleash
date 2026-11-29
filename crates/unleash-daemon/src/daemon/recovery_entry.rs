// SPDX-License-Identifier: Apache-2.0
//! Préparation de l'entrée en reprise sur un Store déjà qualifié.

use std::sync::Arc;

use unleash_domain::{DaemonInstanceId, DaemonMode};
use unleash_protocol::EventEnvelope;
use unleash_store::{DaemonStateRow, UnleashStore};

use crate::error::DaemonError;
use crate::recovery::enter_recovering_and_emit_event;

pub(super) enum RecoveryEntryStore<'a> {
    Sqlite(&'a Arc<UnleashStore>),
    #[cfg(all(test, feature = "mysql"))]
    MySql {
        store: &'a mut unleash_store::mysql::MySqlProjectStore,
        instance: DaemonInstanceId,
    },
}

pub(super) fn join_error(error: &tokio::task::JoinError) -> DaemonError {
    DaemonError::InvalidConfiguration(format!("Join error store init: {error}"))
}

pub(super) async fn prepare_daemon_recovery(
    mut store: RecoveryEntryStore<'_>,
    boot_identity: &str,
) -> Result<(DaemonStateRow, DaemonMode, EventEnvelope), DaemonError> {
    match &mut store {
        RecoveryEntryStore::Sqlite(store) => {
            let store = Arc::clone(store);
            tokio::task::spawn_blocking(move || store.initialize_daemon_principals())
                .await
                .map_err(|error| join_error(&error))??;
        }
        #[cfg(all(test, feature = "mysql"))]
        RecoveryEntryStore::MySql { store, .. } => store.initialize_daemon_principals().await?,
    }

    match store {
        RecoveryEntryStore::Sqlite(store) => {
            let store = Arc::clone(store);
            let boot_identity = boot_identity.to_owned();
            tokio::task::spawn_blocking(move || {
                let instance = DaemonInstanceId::from_uuid(store.config().id_generator.new_uuid());
                enter_recovering_and_emit_event(&store, &boot_identity, instance)
            })
            .await
            .map_err(|error| join_error(&error))?
        }
        #[cfg(all(test, feature = "mysql"))]
        RecoveryEntryStore::MySql { store, instance } => store
            .enter_daemon_recovery(boot_identity, instance)
            .await
            .map_err(DaemonError::Store),
    }
}
