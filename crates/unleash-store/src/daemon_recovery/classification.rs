// SPDX-License-Identifier: Apache-2.0
//! Classification transactionnelle des activités de l'époque précédente.

use rusqlite::Transaction;
use unleash_domain::{Revision, TimestampMs};
use unleash_protocol::{EventCausationKind, EventEnvelope, Sensitivity};
use uuid::Uuid;

use crate::{DaemonStateRow, StoreConfig, StoreError};

use super::{insert_system_event_tx, invocations};

/// Verdict de l'observation OS d'un processus pendant la reprise.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryProcessVerdict {
    /// Le processus reste à réconcilier.
    Suspect,
    /// Le processus n'est plus joignable sous l'identité observée.
    Lost,
    /// Le processus observé porte une identité différente.
    IdentityMismatch,
}

impl RecoveryProcessVerdict {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Suspect => "suspect",
            Self::Lost => "lost",
            Self::IdentityMismatch => "identity_mismatch",
        }
    }
}

pub(super) fn classify_recovery_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    row: &DaemonStateRow,
    started_event_id: Uuid,
    process_verdicts: Vec<(String, RecoveryProcessVerdict)>,
    now_ms: TimestampMs,
) -> Result<Vec<EventEnvelope>, StoreError> {
    let mut emitted_events = Vec::new();
    let auth_str = row.authority_generation.to_string();

    // 1. Marquer les baux actifs d'époques précédentes comme suspects
    tx.execute(
        "UPDATE resource_leases SET state = 'suspect'
         WHERE authority_generation = ?1 AND state = 'held'",
        [&auth_str],
    )?;

    // 2. Classer les actions en vol / dispatch / cancel_requested en outcome_unknown
    let mut stmt = tx.prepare(
        "SELECT action_id, revision, run_id FROM actions
         WHERE authority_generation = ?1
           AND state IN ('dispatching', 'in_flight', 'cancel_requested')",
    )?;
    let rows = stmt.query_map([&auth_str], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut inflight_actions = Vec::new();
    for item in rows {
        inflight_actions.push(item?);
    }
    drop(stmt);

    for (act_id_str, act_rev, _run_id) in inflight_actions {
        let next_act_rev = act_rev.saturating_add(1);
        tx.execute(
            "UPDATE actions SET state = 'outcome_unknown', revision = ?1 WHERE action_id = ?2",
            rusqlite::params![next_act_rev, act_id_str],
        )?;
        tx.execute(
            "UPDATE budget_reservations SET state = 'unknown'
             WHERE action_id = ?1 AND state = 'held'",
            [&act_id_str],
        )?;
        if let Ok(act_uuid) = act_id_str.parse::<Uuid>() {
            let ev_id = config.id_generator.new_uuid();
            let mut p = serde_json::Map::new();
            p.insert(
                String::from("action_id"),
                serde_json::Value::String(act_id_str),
            );
            p.insert(
                String::from("reason"),
                serde_json::Value::String(String::from("daemon_recovery_classification")),
            );
            let env = insert_system_event_tx(
                tx,
                ev_id,
                row.stream_id,
                "action",
                act_uuid,
                Revision::new(u64::try_from(next_act_rev).unwrap_or(1)),
                0,
                "ActionOutcomeUnknown",
                None,
                &format!("uid:{}", row.owner_uid),
                started_event_id,
                EventCausationKind::Event,
                &started_event_id.to_string(),
                p,
                Sensitivity::Project,
                now_ms,
            )?;
            emitted_events.push(env);
        }
    }

    // 3. Classifier les tentatives historiques sans disposer leurs ressources.
    emitted_events.extend(invocations::reconcile_invocations(
        tx,
        config,
        row,
        started_event_id,
        now_ms,
    )?);

    // 4. Mettre à jour l'état des processus observés
    for (proc_id, verdict) in process_verdicts {
        tx.execute(
            "UPDATE processes SET state = ?1, last_observed_at_ms = ?2 WHERE process_id = ?3",
            rusqlite::params![verdict.as_str(), now_ms.as_i64(), proc_id],
        )?;
    }
    Ok(emitted_events)
}
