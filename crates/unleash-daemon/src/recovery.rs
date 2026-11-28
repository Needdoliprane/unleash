// SPDX-License-Identifier: Apache-2.0
//! Barrière de démarrage déterministe et classification de récupération (`starting -> recovering -> ready`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::TransactionBehavior;
use tokio::sync::Notify;
use unleash_domain::{DaemonEpoch, DaemonInstanceId, DaemonMode, Revision, TimestampMs};
use unleash_platform::{ProcessVerification, inspect_process_identity, verify_process_identity};
use unleash_protocol::EventEnvelope;
use unleash_store::{DaemonStateRow, RecoveryProcessVerdict, UnleashStore};
use uuid::Uuid;

use crate::error::DaemonError;

pub(crate) use unleash_store::insert_system_event_tx;

/// Barrière déterministe injectable permettant aux tests d'observer le daemon en mode `recovering`
/// sans aucun `sleep` de synchronisation (`T-F001-006`).
#[derive(Debug, Default)]
pub struct RecoveryGate {
    entered: AtomicBool,
    released: AtomicBool,
    entered_notify: Notify,
    release_notify: Notify,
}

impl RecoveryGate {
    /// Crée une barrière fermée par défaut jusqu'à l'appel à [`Self::release`].
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Signale que le daemon est entré dans le mode `recovering` et attend la libération.
    pub async fn enter_and_wait(&self) {
        self.entered.store(true, Ordering::Release);
        self.entered_notify.notify_waiters();
        while !self.released.load(Ordering::Acquire) {
            self.release_notify.notified().await;
        }
    }

    /// Attend que le daemon ait atteint l'état `recovering`.
    pub async fn wait_until_entered(&self) {
        while !self.entered.load(Ordering::Acquire) {
            self.entered_notify.notified().await;
        }
    }

    /// Libère la barrière afin que la classification de récupération se termine vers `ready`.
    pub fn release(&self) {
        self.released.store(true, Ordering::Release);
        self.release_notify.notify_waiters();
    }
}

/// Fait entrer atomiquement le daemon en mode `recovering`, incrémente `daemon_epoch` si
/// ce n'est pas le tout premier démarrage, enregistre l'instance et journalise `DaemonRecoveryStarted`.
///
/// # Errors
/// Retourne [`DaemonError::Store`] si la transaction échoue.
pub fn enter_recovering_and_emit_event(
    store: &UnleashStore,
    boot_identity: &str,
    new_instance_id: DaemonInstanceId,
) -> Result<(DaemonStateRow, DaemonMode, EventEnvelope), DaemonError> {
    store
        .enter_daemon_recovery(boot_identity, new_instance_id)
        .map_err(DaemonError::Store)
}

/// Classifie les baux, actions en vol, invocations et processus après redémarrage puis
/// fait transiter le daemon de `recovering` vers `ready` (ou `read_only_recovery` si requis).
///
/// # Errors
/// Retourne [`DaemonError`] en cas d'échec de réconciliation ou de transition domaine.
pub fn classify_and_finish_recovery(
    store: &UnleashStore,
    previous_mode: DaemonMode,
    started_event_id: Uuid,
) -> Result<(DaemonStateRow, Vec<EventEnvelope>), DaemonError> {
    // Vérifier les processus vivants avant d'ouvrir la transaction writer SQLite.
    let process_verdicts = inspect_live_processes_read_only(store)?;
    let (row, emitted) =
        store.finish_daemon_recovery(previous_mode, started_event_id, process_verdicts)?;

    // Réconcilier les pins et suppressions d'objets interrompus
    let _obj_report = store.reconcile_objects_and_deletions()?;

    Ok((row, emitted))
}

fn inspect_live_processes_read_only(
    store: &UnleashStore,
) -> Result<Vec<(String, RecoveryProcessVerdict)>, DaemonError> {
    let entries = store.read_live_processes_for_recovery()?;

    let mut verdicts = Vec::with_capacity(entries.len());
    for entry in entries {
        let verdict = match (entry.pid, entry.boot_identity, entry.start_identity) {
            (Some(pid_i64), Some(boot), Some(start)) if pid_i64 > 0 => {
                let pid = u32::try_from(pid_i64).unwrap_or(0);
                match inspect_process_identity(pid) {
                    Ok(observed) => {
                        let expected_uid = u32::try_from(entry.owner_uid).unwrap_or(0);
                        let expected = unleash_platform::OsProcessIdentity {
                            pid,
                            pgid: observed.pgid,
                            owner_uid: expected_uid,
                            boot_identity: unleash_platform::BootIdentity::new(boot)
                                .unwrap_or_else(|_| observed.boot_identity.clone()),
                            start_identity: unleash_platform::StartIdentity::new(start)
                                .unwrap_or_else(|_| observed.start_identity.clone()),
                            backend: observed.backend,
                        };
                        match verify_process_identity(&expected) {
                            Ok(ProcessVerification::Exited | ProcessVerification::BootChanged) => {
                                RecoveryProcessVerdict::Lost
                            }
                            Ok(ProcessVerification::IdentityMismatch { .. }) => {
                                RecoveryProcessVerdict::IdentityMismatch
                            }
                            Ok(_) | Err(_) => RecoveryProcessVerdict::Suspect,
                        }
                    }
                    Err(_) => RecoveryProcessVerdict::Lost,
                }
            }
            _ => RecoveryProcessVerdict::Suspect,
        };
        verdicts.push((entry.process_id, verdict));
    }
    Ok(verdicts)
}

pub(crate) fn read_daemon_state_row_tx(
    tx: &rusqlite::Transaction<'_>,
) -> Result<DaemonStateRow, unleash_store::StoreError> {
    tx.query_row(
        "SELECT owner_uid, authority_generation, daemon_epoch, daemon_instance_id, boot_identity,
                stream_id, schema_version, mode, revision, started_at_ms
         FROM daemon_state WHERE singleton = 1",
        [],
        |r| {
            let owner_uid_i64: i64 = r.get(0)?;
            let auth_str: String = r.get(1)?;
            let epoch_i64: i64 = r.get(2)?;
            let inst_str: String = r.get(3)?;
            let boot_id: String = r.get(4)?;
            let stream_str: String = r.get(5)?;
            let schema_ver: i64 = r.get(6)?;
            let mode_str: String = r.get(7)?;
            let rev_i64: i64 = r.get(8)?;
            let started_i64: i64 = r.get(9)?;

            let auth = auth_str
                .parse()
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            let inst = inst_str
                .parse()
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            let stream_id = stream_str
                .parse()
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            let mode = match mode_str.as_str() {
                "starting" => DaemonMode::Starting,
                "recovering" => DaemonMode::Recovering,
                "ready" => DaemonMode::Ready,
                "degraded" => DaemonMode::Degraded,
                "read_only_recovery" => DaemonMode::ReadOnlyRecovery,
                "draining" => DaemonMode::Draining,
                "stopped" => DaemonMode::Stopped,
                _ => {
                    return Err(rusqlite::Error::InvalidColumnType(
                        7,
                        String::from("mode"),
                        rusqlite::types::Type::Text,
                    ));
                }
            };

            Ok(DaemonStateRow {
                owner_uid: u32::try_from(owner_uid_i64).unwrap_or(0),
                authority_generation: auth,
                daemon_epoch: DaemonEpoch::new(u64::try_from(epoch_i64).unwrap_or(1)),
                daemon_instance_id: inst,
                boot_identity: boot_id,
                stream_id,
                schema_version: schema_ver,
                mode,
                revision: Revision::new(u64::try_from(rev_i64).unwrap_or(0)),
                started_at_ms: TimestampMs::new(started_i64),
            })
        },
    )
    .map_err(unleash_store::StoreError::from_rusqlite)
}

/// Vérifie s'il reste des actions en vol non résolues (distinctes de `outcome_unknown` déjà classifiées).
///
/// # Errors
/// Retourne [`DaemonError`] en cas d'erreur de lecture.
pub fn has_unresolved_inflight_actions(store: &UnleashStore) -> Result<Vec<String>, DaemonError> {
    let rows = store.read_snapshot(|conn, _ctx| {
        let mut stmt = conn.prepare(
            "SELECT action_id FROM actions WHERE state IN ('dispatching', 'in_flight', 'cancel_requested')",
        )?;
        let iter = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for item in iter {
            out.push(item?);
        }
        Ok(out)
    })?;
    Ok(rows)
}

#[allow(
    dead_code,
    reason = "TransactionBehavior import kept for clarity if extended"
)]
const _: TransactionBehavior = TransactionBehavior::Immediate;
