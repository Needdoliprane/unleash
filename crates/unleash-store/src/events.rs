// SPDX-License-Identifier: Apache-2.0
//! Journal d'événements, outbox durable, inbox transactionnelle, `dead_letter` et `SubscribeEvents` (`REQ-PERSIST-003`).

use serde::{Deserialize, Serialize};
use unleash_domain::{
    AuthorityGeneration, DaemonEpoch, Sequence, Sha256Digest, StreamId, TimestampMs,
};
use unleash_protocol::{EventCursor, EventEnvelope};
use uuid::Uuid;

/// Nombre maximal de tentatives non transitoires avant passage en `dead_letter` (ADR-02).
pub const MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS: i64 = 8;

/// Parallélisme maximal entre agrégats dans le dispatcher outbox (ADR-02).
pub const MAX_OUTBOX_AGGREGATE_PARALLELISM: usize = 32;

/// État d'une entrée `outbox`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxState {
    /// En attente de livraison.
    Pending,
    /// Louée par le dispatcher dans l'époque courante.
    Leased,
    /// Acquittée après consommation réussie.
    Acked,
    /// En échec définitif après 8 échecs non transitoires.
    DeadLetter,
}

/// Entrée `outbox` prête ou louée pour livraison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxDispatchItem {
    /// Identifiant de l'événement.
    pub event_id: Uuid,
    /// Séquence de l'événement dans le flux.
    pub sequence: Sequence,
    /// Agrégat concerné (pour ordre par `(destination, aggregate_id)`).
    pub aggregate_type: String,
    /// Identifiant d'agrégat.
    pub aggregate_id: Uuid,
    /// Destination (`inbox.consumer_id`).
    pub destination: String,
    /// Clé d'idempotence de livraison.
    pub delivery_key: String,
    /// Nombre de tentatives déjà effectuées.
    pub delivery_attempt: i64,
    /// Époque de lease si louée.
    pub lease_epoch: Option<DaemonEpoch>,
    /// Enveloppe complète de l'événement à livrer.
    pub envelope: EventEnvelope,
}

/// Entrée `dead_letter` exposée à `GetHealth` et `GetDaemonStatus` (ADR-02).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeadLetterItem {
    /// Consommateur cible (`outbox.destination`).
    pub consumer_id: String,
    /// Identifiant de l'événement en échec.
    pub event_id: Uuid,
    /// Dernière erreur enregistrée.
    pub last_error: String,
    /// Nombre total de tentatives.
    pub delivery_attempt: i64,
    /// Version du consommateur ayant échoué.
    pub consumer_version: Option<String>,
    /// Lignée associée.
    pub authority_generation: Option<AuthorityGeneration>,
}

/// Résultat d'application dédupliquée d'un événement dans `inbox`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxApplyOutcome {
    /// Première application : effet métier et ligne `inbox` committés atomiquement.
    Applied {
        /// Empreinte du résultat déterministe.
        result_hash: Sha256Digest,
    },
    /// Doublon détecté dans `inbox` : aucune seconde mutation exécutée.
    AlreadyProcessed {
        /// Empreinte conservée du premier traitement.
        result_hash: Sha256Digest,
    },
}

/// Résultat de lecture incrémentale d'événements (`ReadEvents` / `SubscribeEvents`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadEventsOutcome {
    /// Lot ordonné d'événements et curseur résultant.
    Events {
        /// Événements lus.
        events: Vec<EventEnvelope>,
        /// Curseur atteint.
        cursor: EventCursor,
    },
    /// Curseur expiré (> 7 j), tombstoné, au-delà du journal ou flux changé.
    ResyncRequired {
        /// Identifiant du flux actif.
        stream_id: StreamId,
        /// Watermark courant à recharger via snapshot.
        current_watermark: EventCursor,
        /// Motif du resync.
        reason: String,
    },
}

/// Rapport de purge de `inbox` ou de `events` (`PurgeHistory`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeStats {
    /// Nombre de lignes purgées (supprimées pour `inbox`, tombstonées pour `events`).
    pub affected_rows: usize,
    /// Indique si un `PRAGMA wal_checkpoint(TRUNCATE)` final a été exécuté.
    pub wal_truncated: bool,
    /// Timestamp de fin.
    pub completed_at_ms: TimestampMs,
}

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction};
use unleash_domain::{BackupId, ReceiptId, Revision};
use unleash_protocol::{EventCausation, EventCausationKind, Sensitivity};

use crate::backup::BackupRetentionTier;
use crate::commands::read_daemon_state_conn;
use crate::config::{EVENT_AND_INBOX_MIN_RETENTION_MS, StoreConfig};
use crate::error::StoreError;
use crate::objects::{PrepareObjectDeletionRequest, tx_prepare_object_deletion};
use crate::projects_settings::{RetentionClass, resolve_effective_retention_tx};

fn check_cursor_retention_resync(
    conn: &Connection,
    now_ms: TimestampMs,
    stream_id: StreamId,
    watermark: EventCursor,
    after_seq_i64: i64,
) -> Result<Option<ReadEventsOutcome>, StoreError> {
    if after_seq_i64 > 0 {
        let cursor_rec: Option<(i64, String)> = conn
            .query_row(
                "SELECT recorded_at_ms, payload_state FROM events WHERE stream_id = ?1 AND sequence = ?2",
                rusqlite::params![stream_id.to_string(), after_seq_i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)?;
        if let Some((rec_ms, pstate)) = cursor_rec
            && (pstate == "tombstone"
                || now_ms.as_i64().saturating_sub(rec_ms) > EVENT_AND_INBOX_MIN_RETENTION_MS)
        {
            return Ok(Some(resync_required(
                stream_id,
                watermark,
                "curseur dépassé ou historique tombstoné",
            )));
        }
    }
    let has_tombstone_after: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM events
             WHERE stream_id = ?1 AND sequence > ?2 AND payload_state = 'tombstone'",
            rusqlite::params![stream_id.to_string(), after_seq_i64],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    if has_tombstone_after > 0 {
        return Ok(Some(resync_required(
            stream_id,
            watermark,
            "événements non consommés déjà tombstonés",
        )));
    }
    Ok(None)
}

fn resync_required(
    stream_id: StreamId,
    current_watermark: EventCursor,
    reason: &str,
) -> ReadEventsOutcome {
    ReadEventsOutcome::ResyncRequired {
        stream_id,
        current_watermark,
        reason: reason.to_owned(),
    }
}

fn read_event_watermark(conn: &Connection, stream_id: StreamId) -> Result<EventCursor, StoreError> {
    let max_seq_i64: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
            [stream_id.to_string()],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    Ok(EventCursor::new(
        stream_id,
        Sequence::new(u64::try_from(max_seq_i64).unwrap_or(0)),
    ))
}

pub(crate) fn read_events_with_window(
    conn: &Connection,
    now_ms: TimestampMs,
    requested_stream_id: StreamId,
    after_sequence: Sequence,
    limit: u32,
    cursor_recorded_at_ms: Option<TimestampMs>,
) -> Result<ReadEventsOutcome, StoreError> {
    let daemon = read_daemon_state_conn(conn)?;
    let watermark = read_event_watermark(conn, daemon.stream_id)?;

    if requested_stream_id != daemon.stream_id {
        return Ok(resync_required(
            daemon.stream_id,
            watermark,
            "stream_id changé (après restauration)",
        ));
    }

    // A client may have observed a newer position before a same-stream
    // restart. An empty page would drop new events reusing those numbers.
    if after_sequence > watermark.sequence {
        return Ok(resync_required(
            daemon.stream_id,
            watermark,
            "curseur au-delà de la dernière séquence du journal",
        ));
    }

    if let Some(cursor_ts) = cursor_recorded_at_ms
        && now_ms.as_i64().saturating_sub(cursor_ts.as_i64()) > EVENT_AND_INBOX_MIN_RETENTION_MS
    {
        return Ok(resync_required(
            daemon.stream_id,
            watermark,
            "curseur antérieur à la fenêtre garantie de 7 jours",
        ));
    }

    let after_seq_i64 = i64::try_from(after_sequence.as_u64()).unwrap_or(i64::MAX);
    if let Some(resync) =
        check_cursor_retention_resync(conn, now_ms, daemon.stream_id, watermark, after_seq_i64)?
    {
        return Ok(resync);
    }

    let lim_i64 = i64::from(limit.max(1));
    let mut stmt = conn
        .prepare(
            "SELECT event_id, stream_id, sequence, event_type, schema_version, occurred_at_ms,
                    recorded_at_ms, project_id, aggregate_id, aggregate_revision, actor_ref,
                    correlation_id, causation_kind, causation_id, command_id, payload_hash,
                    payload_json, sensitivity
             FROM events
             WHERE stream_id = ?1 AND sequence > ?2
             ORDER BY sequence ASC
             LIMIT ?3",
        )
        .map_err(StoreError::from_rusqlite)?;

    let rows = stmt
        .query_map(
            rusqlite::params![daemon.stream_id.to_string(), after_seq_i64, lim_i64],
            row_to_event_envelope,
        )
        .map_err(StoreError::from_rusqlite)?;

    let mut events = Vec::new();
    for item in rows {
        events.push(item.map_err(StoreError::from_rusqlite)?);
    }

    let end_cursor = events.last().map_or(watermark, |e| {
        EventCursor::new(daemon.stream_id, e.sequence)
    });

    Ok(ReadEventsOutcome::Events {
        events,
        cursor: end_cursor,
    })
}

/// Convertit un identifiant d'agrégat (`UUID` canonique ou chaîne domaine préfixée telle que
/// `snap-…`, `gen-…`, `pub-…`) en `UUID` déterministe canonique partagé entre écritures,
/// `SubscribeEvents` et `SearchEvents`.
#[must_use]
pub fn deterministic_aggregate_uuid(raw: &str) -> Uuid {
    if let Ok(uuid) = Uuid::parse_str(raw) {
        return uuid;
    }
    let digest = Sha256Digest::from_bytes(raw.as_bytes());
    let mut bytes = [0_u8; 16];
    for (dst, src) in bytes.iter_mut().zip(digest.as_raw_bytes().iter()) {
        *dst = *src;
    }
    Uuid::from_bytes(bytes)
}

fn row_to_event_envelope(r: &rusqlite::Row<'_>) -> rusqlite::Result<EventEnvelope> {
    let event_id_str: String = r.get(0)?;
    let stream_str: String = r.get(1)?;
    let seq_i64: i64 = r.get(2)?;
    let event_type: String = r.get(3)?;
    let schema_ver: u32 = r.get(4)?;
    let occ_ms: i64 = r.get(5)?;
    let rec_ms: i64 = r.get(6)?;
    let proj_opt: Option<String> = r.get(7)?;
    let agg_id_str: String = r.get(8)?;
    let agg_rev_i64: i64 = r.get(9)?;
    let actor_ref: String = r.get(10)?;
    let corr_str: String = r.get(11)?;
    let caus_kind_str: String = r.get(12)?;
    let caus_id: String = r.get(13)?;
    let cmd_id_opt: Option<String> = r.get(14)?;
    let payload_hash_str: String = r.get(15)?;
    let payload_json_str: String = r.get(16)?;
    let sens_str: String = r.get(17)?;

    let event_id: Uuid = event_id_str
        .parse()
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let stream_id: StreamId = stream_str
        .parse()
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let project_id = match proj_opt {
        Some(p) => Some(
            p.parse()
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?,
        ),
        None => None,
    };
    let aggregate_id = deterministic_aggregate_uuid(&agg_id_str);
    let correlation_id = deterministic_aggregate_uuid(&corr_str);
    let command_id = match cmd_id_opt {
        Some(c) => Some(
            c.parse()
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?,
        ),
        None => None,
    };
    let payload_hash: Sha256Digest = payload_hash_str
        .parse()
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let payload: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&payload_json_str)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;

    let caus_kind = match caus_kind_str.as_str() {
        "command" => EventCausationKind::Command,
        "event" => EventCausationKind::Event,
        "action" => EventCausationKind::Action,
        "timer" => EventCausationKind::Timer,
        _ => EventCausationKind::External,
    };
    let sensitivity = match sens_str.as_str() {
        "public" => Sensitivity::Public,
        "project" => Sensitivity::Project,
        "confidential" => Sensitivity::Confidential,
        _ => Sensitivity::Restricted,
    };

    Ok(EventEnvelope {
        event_id,
        stream_id,
        sequence: Sequence::new(u64::try_from(seq_i64).unwrap_or(1)),
        event_type,
        schema_version: schema_ver,
        occurred_at: DateTime::<Utc>::from_timestamp_millis(occ_ms).unwrap_or(DateTime::UNIX_EPOCH),
        recorded_at: DateTime::<Utc>::from_timestamp_millis(rec_ms).unwrap_or(DateTime::UNIX_EPOCH),
        project_id,
        aggregate_id,
        aggregate_revision: Revision::new(u64::try_from(agg_rev_i64).unwrap_or(1)),
        actor_ref,
        correlation_id,
        causation: EventCausation {
            kind: caus_kind,
            id: caus_id,
        },
        command_id,
        payload_hash,
        payload,
        sensitivity,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Requête SQL de location bornée par agrégat et mise à jour atomique outbox"
)]
pub(crate) fn tx_lease_outbox_batch(
    tx: &Transaction<'_>,
    authority: AuthorityGeneration,
    daemon_epoch: DaemonEpoch,
    now_ms: TimestampMs,
    destination: &str,
    limit: usize,
) -> Result<Vec<OutboxDispatchItem>, StoreError> {
    let global_frozen: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM recovery_scope_freezes WHERE global_freeze = 1 AND state = 'frozen'",
            [],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    if global_frozen > 0 {
        return Ok(Vec::new());
    }

    let current_leased: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM outbox WHERE state = 'leased'",
            [],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let avail = MAX_OUTBOX_AGGREGATE_PARALLELISM
        .saturating_sub(usize::try_from(current_leased).unwrap_or(0));
    let cap = limit.min(avail);
    if cap == 0 {
        return Ok(Vec::new());
    }

    let mut stmt = tx
        .prepare(
            "SELECT e.event_id, e.stream_id, e.sequence, e.event_type, e.schema_version, e.occurred_at_ms,
                    e.recorded_at_ms, e.project_id, e.aggregate_id, e.aggregate_revision, e.actor_ref,
                    e.correlation_id, e.causation_kind, e.causation_id, e.command_id, e.payload_hash,
                    e.payload_json, e.sensitivity, e.aggregate_type, o.delivery_key, o.delivery_attempt
             FROM outbox o
             JOIN events e ON e.event_id = o.event_id
             WHERE o.destination = ?1
               AND o.state = 'pending'
               AND o.next_attempt_at_ms <= ?2
               AND NOT EXISTS (
                   SELECT 1 FROM recovery_scope_freezes f
                   WHERE f.state = 'frozen'
                     AND (f.scope_id = e.project_id OR f.scope_id = e.aggregate_id)
               )
               AND NOT EXISTS (
                   SELECT 1 FROM outbox o2
                   JOIN events e2 ON e2.event_id = o2.event_id
                   WHERE o2.destination = o.destination
                     AND e2.aggregate_type = e.aggregate_type
                     AND e2.aggregate_id = e.aggregate_id
                     AND (o2.state = 'leased' OR (o2.state IN ('pending', 'dead_letter') AND e2.sequence < e.sequence))
               )
             ORDER BY e.sequence ASC
             LIMIT ?3",
        )
        .map_err(StoreError::from_rusqlite)?;

    let mut candidates = Vec::new();
    let rows = stmt
        .query_map(
            rusqlite::params![
                destination,
                now_ms.as_i64(),
                i64::try_from(cap).unwrap_or(32)
            ],
            |r| {
                let env = row_to_event_envelope(r)?;
                let agg_type: String = r.get(18)?;
                let del_key: String = r.get(19)?;
                let del_att: i64 = r.get(20)?;
                Ok((env, agg_type, del_key, del_att))
            },
        )
        .map_err(StoreError::from_rusqlite)?;

    for item in rows {
        candidates.push(item.map_err(StoreError::from_rusqlite)?);
    }
    drop(stmt);

    let mut out = Vec::new();
    let mut seen_aggs = std::collections::HashSet::new();
    let epoch_i64 = i64::try_from(daemon_epoch.as_u64()).unwrap_or(1);

    for (env, agg_type, del_key, del_att) in candidates {
        if !seen_aggs.insert((agg_type.clone(), env.aggregate_id)) {
            continue;
        }
        tx.execute(
            "UPDATE outbox
             SET state = 'leased', authority_generation = ?1, lease_epoch = ?2
             WHERE event_id = ?3 AND destination = ?4",
            rusqlite::params![
                authority.to_string(),
                epoch_i64,
                env.event_id.to_string(),
                destination
            ],
        )
        .map_err(StoreError::from_rusqlite)?;

        out.push(OutboxDispatchItem {
            event_id: env.event_id,
            sequence: env.sequence,
            aggregate_type: agg_type,
            aggregate_id: env.aggregate_id,
            destination: destination.to_owned(),
            delivery_key: del_key,
            delivery_attempt: del_att,
            lease_epoch: Some(daemon_epoch),
            envelope: env,
        });
    }

    Ok(out)
}

pub(crate) fn tx_apply_inbox_event<F>(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    consumer_id: &str,
    event_id: Uuid,
    result_hash: Sha256Digest,
    mutation_fn: F,
) -> Result<InboxApplyOutcome, StoreError>
where
    F: FnOnce(&Transaction<'_>) -> Result<(), StoreError>,
{
    let ev_str = event_id.to_string();
    let existing_hash: Option<String> = tx
        .query_row(
            "SELECT result_hash FROM inbox WHERE consumer_id = ?1 AND event_id = ?2",
            rusqlite::params![consumer_id, ev_str],
            |r| r.get(0),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;

    if let Some(prev) = existing_hash {
        let parsed = prev.parse::<Sha256Digest>()?;
        return Ok(InboxApplyOutcome::AlreadyProcessed {
            result_hash: parsed,
        });
    }

    mutation_fn(tx)?;

    tx.execute(
        "INSERT INTO inbox (consumer_id, event_id, processed_at_ms, result_hash)
         VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![
            consumer_id,
            ev_str,
            now_ms.as_i64(),
            result_hash.as_prefixed_str()
        ],
    )
    .map_err(StoreError::from_rusqlite)?;

    Ok(InboxApplyOutcome::Applied { result_hash })
}

fn outbox_delivery_state(
    tx: &Transaction<'_>,
    event_id: Uuid,
    destination: &str,
) -> Result<(String, i64, i64), StoreError> {
    tx.query_row(
        "SELECT state, delivery_attempt, permanent_failures FROM outbox WHERE event_id = ?1 AND destination = ?2",
        rusqlite::params![event_id.to_string(), destination],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()?
    .ok_or_else(|| {
        StoreError::NotFound(format!(
            "entrée outbox introuvable : ({event_id}, {destination})"
        ))
    })
}

fn closed_delivery(state: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: format!("livraison outbox déjà close ({state})"),
    }
}

fn open_delivery_counters(
    tx: &Transaction<'_>,
    event_id: Uuid,
    destination: &str,
) -> Result<(i64, i64), StoreError> {
    let (state, attempts, permanent_failures) = outbox_delivery_state(tx, event_id, destination)?;
    match state.as_str() {
        "pending" | "leased" => Ok((attempts, permanent_failures)),
        _ => Err(closed_delivery(&state)),
    }
}

pub(crate) fn tx_ack_outbox(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    event_id: Uuid,
    destination: &str,
) -> Result<(), StoreError> {
    let updated = tx.execute(
        "UPDATE outbox SET state = 'acked', acked_at_ms = ?1, lease_epoch = NULL
         WHERE event_id = ?2 AND destination = ?3 AND state IN ('pending', 'leased')",
        rusqlite::params![now_ms.as_i64(), event_id.to_string(), destination],
    )?;
    if updated == 0 {
        // Une confirmation répétée garde la date du premier acquittement.
        let (state, _, _) = outbox_delivery_state(tx, event_id, destination)?;
        if state != "acked" {
            return Err(closed_delivery(&state));
        }
    }
    Ok(())
}

pub(crate) fn tx_record_transient_failure(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    event_id: Uuid,
    destination: &str,
    error_message: &str,
    jitter_bps: i16,
) -> Result<TimestampMs, StoreError> {
    const MAX_DELAY_MS: i64 = 60_000;
    let (attempt, _) = open_delivery_counters(tx, event_id, destination)?;
    let next_attempt = attempt.saturating_add(1);
    let shift = u32::try_from(attempt.clamp(0, 10)).unwrap_or(10);
    let base_ms = 200_i64.saturating_mul(1_i64 << shift).min(MAX_DELAY_MS);
    let clamped_jitter = i64::from(jitter_bps.clamp(-2000, 2000));
    let jittered = base_ms.saturating_add(base_ms.saturating_mul(clamped_jitter) / 10_000);
    let next_at = now_ms.as_i64().saturating_add(jittered.min(MAX_DELAY_MS));

    tx.execute(
        "UPDATE outbox
         SET state = 'pending', lease_epoch = NULL, delivery_attempt = ?1, next_attempt_at_ms = ?2, last_error = ?3
         WHERE event_id = ?4 AND destination = ?5",
        rusqlite::params![
            next_attempt,
            next_at,
            error_message,
            event_id.to_string(),
            destination
        ],
    )
    .map_err(StoreError::from_rusqlite)?;

    Ok(TimestampMs::new(next_at))
}

pub(crate) fn tx_record_non_transient_failure(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    event_id: Uuid,
    destination: &str,
    error_message: &str,
    aggregate_blocking_target: Option<(&str, Uuid)>,
) -> Result<bool, StoreError> {
    let (cur_attempts, cur_permanent) = open_delivery_counters(tx, event_id, destination)?;
    let next_attempts = cur_attempts.saturating_add(1);
    let next_permanent = cur_permanent.saturating_add(1);
    let is_dead = next_permanent >= MAX_OUTBOX_NON_TRANSIENT_ATTEMPTS;
    let new_state = if is_dead { "dead_letter" } else { "pending" };

    tx.execute(
        "UPDATE outbox
         SET state = ?1, lease_epoch = NULL, delivery_attempt = ?2, permanent_failures = ?3,
             last_error = ?4, consumer_version = ?5
         WHERE event_id = ?6 AND destination = ?7",
        rusqlite::params![
            new_state,
            next_attempts,
            next_permanent,
            error_message,
            config.consumer_version,
            event_id.to_string(),
            destination
        ],
    )
    .map_err(StoreError::from_rusqlite)?;

    if is_dead && let Some((agg_kind, agg_id)) = aggregate_blocking_target {
        // A delivery can fail after its dependent aggregate has finished.
        // Keep the dead letter, but do not reopen an immutable terminal state.
        let id_str = agg_id.to_string();
        match agg_kind {
            "mission" => {
                let changed = tx.execute(
                    "UPDATE missions SET state = 'blocked', revision = revision + 1
                     WHERE mission_id = ?1 AND state NOT IN ('succeeded','failed','cancelled')",
                    [&id_str],
                )?;
                if changed == 1 {
                    let (project, revision): (String, i64) = tx.query_row(
                        "SELECT project_id, revision FROM missions WHERE mission_id=?1",
                        [&id_str],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?;
                    let revision = u64::try_from(revision).map_err(|_| {
                        StoreError::InvariantViolation("révision de mission négative".to_owned())
                    })?;
                    crate::mechanical_replay::append_internal_event(
                        tx,
                        config,
                        &read_daemon_state_conn(tx)?,
                        config.clock.now_ms(),
                        "mission",
                        agg_id,
                        Revision::new(revision),
                        Some(project.parse()?),
                        "MissionBlocked",
                        &serde_json::json!({
                            "mission_id": agg_id,
                            "state": "blocked",
                            "reason": "DELIVERY_DEAD_LETTER",
                            "source_event_id": event_id,
                            "destination": destination,
                        }),
                    )?;
                }
            }
            "workflow_run" => {
                tx.execute(
                    "UPDATE workflow_runs SET state = 'blocked', revision = revision + 1
                     WHERE run_id = ?1 AND state NOT IN ('succeeded','failed','cancelled')",
                    [&id_str],
                )
                .map_err(StoreError::from_rusqlite)?;
            }
            "goal" => {
                tx.execute(
                    "UPDATE goals SET state = 'blocked', revision = revision + 1
                     WHERE goal_id = ?1 AND state NOT IN ('achieved','cancelled')",
                    [&id_str],
                )
                .map_err(StoreError::from_rusqlite)?;
            }
            "agent" => {
                tx.execute(
                    "UPDATE agents SET state = 'blocked', revision = revision + 1
                     WHERE agent_id = ?1 AND state != 'retired'",
                    [&id_str],
                )
                .map_err(StoreError::from_rusqlite)?;
            }
            _ => {}
        }
    }

    Ok(is_dead)
}

fn map_dead_letter_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DeadLetterItem> {
    let ev_str: String = r.get(1)?;
    let ev_id: Uuid = ev_str
        .parse()
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let auth_opt: Option<String> = r.get(5)?;
    let auth = match auth_opt {
        Some(s) => Some(
            s.parse::<AuthorityGeneration>()
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?,
        ),
        None => None,
    };
    Ok(DeadLetterItem {
        consumer_id: r.get(0)?,
        event_id: ev_id,
        last_error: r.get(2)?,
        delivery_attempt: r.get(3)?,
        consumer_version: r.get(4)?,
        authority_generation: auth,
    })
}

pub(crate) fn read_dead_letters_conn(conn: &Connection) -> Result<Vec<DeadLetterItem>, StoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT destination, event_id, COALESCE(last_error, ''), delivery_attempt, consumer_version, authority_generation
             FROM outbox WHERE state = 'dead_letter' ORDER BY event_id ASC, destination ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([], map_dead_letter_row)
        .map_err(StoreError::from_rusqlite)?;
    let mut items = Vec::new();
    for item in rows {
        items.push(item.map_err(StoreError::from_rusqlite)?);
    }
    Ok(items)
}

pub(crate) fn read_dead_letters_for_projects_conn(
    conn: &Connection,
    allowed_projects: &std::collections::HashSet<unleash_domain::ProjectId>,
) -> Result<Vec<DeadLetterItem>, StoreError> {
    if allowed_projects.is_empty() {
        return Ok(Vec::new());
    }
    let project_ids: Vec<String> = allowed_projects.iter().map(ToString::to_string).collect();
    let scope_json = serde_json::to_string(&project_ids)?;
    let mut stmt = conn
        .prepare(
            "SELECT o.destination, o.event_id, COALESCE(o.last_error, ''), o.delivery_attempt, o.consumer_version, o.authority_generation
             FROM outbox o
             JOIN events e ON e.event_id = o.event_id
             WHERE o.state = 'dead_letter'
               AND e.project_id IN (SELECT value FROM json_each(?1))
             ORDER BY o.event_id ASC, o.destination ASC",
        )
        .map_err(StoreError::from_rusqlite)?;
    let rows = stmt
        .query_map([scope_json], map_dead_letter_row)
        .map_err(StoreError::from_rusqlite)?;
    let mut items = Vec::new();
    for item in rows {
        items.push(item.map_err(StoreError::from_rusqlite)?);
    }
    Ok(items)
}

pub(crate) fn tx_purge_expired_inbox(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    clock_uncertain: bool,
) -> Result<usize, StoreError> {
    if clock_uncertain {
        return Ok(0);
    }
    let cutoff = now_ms
        .as_i64()
        .saturating_sub(EVENT_AND_INBOX_MIN_RETENTION_MS);
    let deleted = tx
        .execute(
            "DELETE FROM inbox
             WHERE EXISTS (
                 SELECT 1 FROM outbox o
                 WHERE o.event_id = inbox.event_id
                   AND o.destination = inbox.consumer_id
                   AND o.state = 'acked'
                   AND o.acked_at_ms IS NOT NULL
                   AND o.acked_at_ms <= ?1
             )",
            [cutoff],
        )
        .map_err(StoreError::from_rusqlite)?;
    Ok(deleted)
}

pub(crate) fn tx_purge_history(
    tx: &Transaction<'_>,
    now_ms: TimestampMs,
    older_than_ms: TimestampMs,
    clock_uncertain: bool,
) -> Result<usize, StoreError> {
    if clock_uncertain {
        return Ok(0);
    }
    let min_cutoff = now_ms
        .as_i64()
        .saturating_sub(EVENT_AND_INBOX_MIN_RETENTION_MS);
    let effective_cutoff = older_than_ms.as_i64().min(min_cutoff);
    let updated = tx
        .execute(
            "UPDATE events
             SET payload_state = 'tombstone',
                 payload_json = '{\"tombstoned\":true}'
             WHERE payload_state = 'full'
               AND recorded_at_ms <= ?1
               AND NOT EXISTS (
                   SELECT 1 FROM outbox o
                   WHERE o.event_id = events.event_id AND o.state != 'acked'
               )",
            [effective_cutoff],
        )
        .map_err(StoreError::from_rusqlite)?;
    Ok(updated)
}

/// Requête d'exécution de purge sous politique Q-12 (`PurgeHistory` / `unleash.retention.default.v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPurgeRequest {
    /// Portée des paramètres de rétention appliqués (`"user"`, `"project"`, ...).
    pub scope_kind: String,
    /// Identifiant de portée (`"default"` ou `project_id`).
    pub scope_id: String,
    /// Acteur ayant demandé ou déclenché la purge.
    pub requested_by_actor: String,
    /// Motif auditée de purge.
    pub reason: String,
    /// Borne supérieure explicite optionnelle pour le tombstoning événements (toujours >= 7 j).
    pub older_than_override_ms: Option<TimestampMs>,
    /// Vrai si déclenchée automatiquement par le balayage périodique (suspendu si `clock_uncertain`).
    pub is_automatic_sweep: bool,
}

/// État durable d'une purge logique et de ses suppressions physiques/checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPurgeStatusRecord {
    /// Identifiant durable, également porté par `result_ref`.
    pub purge_id: String,
    /// Reçu causal lorsqu'il s'agit d'une commande.
    pub command_receipt_id: Option<ReceiptId>,
    /// Nombre d'intentions de suppression préparées au commit.
    pub objects_deletion_prepared_count: usize,
    /// Intentions dont l'unlink/finalisation reste en attente.
    pub pending_deletions: usize,
    /// Intentions arrêtées sur un objet étranger ou corrompu préservé.
    pub quarantined_deletions: usize,
    /// Checkpoint de fin de purge effectivement réussi.
    pub wal_checkpoint_truncated: bool,
    /// `pending`, `quarantined`, `checkpoint_pending` ou `completed`.
    pub state: String,
}

pub(crate) fn read_retention_purge_statuses_conn(
    conn: &Connection,
) -> Result<Vec<RetentionPurgeStatusRecord>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT p.purge_id, p.command_receipt_id, p.objects_purged_count, p.wal_checkpoint_truncated,
            (SELECT COUNT(*) FROM object_deletions d WHERE d.reason = 'retention_q12:' || p.purge_id AND d.state != 'completed'),
            (SELECT COUNT(*) FROM object_deletions d JOIN object_records o ON o.object_hash = d.object_hash
                AND o.object_generation = d.object_generation
                WHERE d.reason = 'retention_q12:' || p.purge_id AND d.state = 'completed' AND o.state != 'tombstone')
         FROM retention_purges p ORDER BY p.executed_at_ms, p.purge_id"
    ).map_err(StoreError::from_rusqlite)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut records = Vec::new();
    for row in rows {
        let (purge_id, receipt, count, checkpoint, pending, quarantined) =
            row.map_err(StoreError::from_rusqlite)?;
        records.push(RetentionPurgeStatusRecord {
            purge_id,
            command_receipt_id: receipt.as_deref().map(str::parse).transpose()?,
            objects_deletion_prepared_count: usize::try_from(count).unwrap_or(0),
            pending_deletions: usize::try_from(pending).unwrap_or(0),
            quarantined_deletions: usize::try_from(quarantined).unwrap_or(0),
            wal_checkpoint_truncated: checkpoint,
            state: if quarantined > 0 {
                "quarantined"
            } else if pending > 0 {
                "pending"
            } else if !checkpoint {
                "checkpoint_pending"
            } else {
                "completed"
            }
            .to_owned(),
        });
    }
    Ok(records)
}
/// Sauvegarde gérée impactée pouvant conserver des octets antérieurs à la purge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AffectedBackupEntry {
    /// Identifiant de la sauvegarde gérée.
    pub backup_id: BackupId,
    /// Niveau de rotation (`daily`, `weekly`, `manual`).
    pub retention_tier: BackupRetentionTier,
    /// Chemin de destination de la sauvegarde.
    pub destination_path: Option<String>,
    /// Date de création de la sauvegarde.
    pub created_at_ms: TimestampMs,
    /// Échéance maximale en jours, inconnue pour une rotation par nombre de copies.
    pub max_residual_days: Option<u32>,
}

/// Rapport complet d'audit retourné par `execute_retention_purge` (`PurgeHistory` Q-12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPurgeReport {
    /// Identifiant unique d'audit dans `retention_purges`.
    pub purge_id: String,
    /// Identifiant de politique appliqué (`unleash.retention.default.v1`).
    pub policy_version: String,
    /// Vrai si le balayage a été suspendu par horloge incertaine (`clock_uncertain`).
    pub suspended_clock_uncertain: bool,
    /// Événements passés à `payload_state = 'tombstone'` (lignes préservées).
    pub events_tombstoned_count: usize,
    /// Reçus de commande passés à `response_state = 'tombstone'`.
    pub receipts_tombstoned_count: usize,
    /// Objets expirés dont la suppression durable est engagée (finalisés avant retour réussi de la façade).
    pub objects_purged_count: usize,
    /// Objets/événements âgés épargnés car requis par un run/action/preuve/version/pin actif.
    pub protected_skipped_count: usize,
    /// Sauvegardes locales susceptibles de conserver ces octets. Leur durée résiduelle est indéterminée.
    pub affected_backups: Vec<AffectedBackupEntry>,
    /// Limites explicites affichées (`APFS`/Time Machine, exports remis, copies distantes, manuelles).
    pub limitations: Vec<String>,
    /// Vrai après exécution effective de `PRAGMA wal_checkpoint(TRUNCATE)`.
    pub wal_checkpoint_truncated: bool,
    /// Taille observée du fichier `-wal` après troncature.
    pub wal_bytes_after: u64,
    /// Horodatage d'exécution.
    pub executed_at_ms: TimestampMs,
}

fn retention_limitations() -> Vec<String> {
    vec![
        "Les sauvegardes gérées suivent une rotation par nombre lors des sauvegardes suivantes (7 quotidiennes et 4 hebdomadaires). La durée résiduelle est indéterminée.".to_owned(),
        "Unleash n'efface ni les sauvegardes manuelles ou externes, ni les snapshots APFS / Time Machine, ni les exports déjà remis, ni les copies conservées chez les fournisseurs distants.".to_owned(),
    ]
}

fn is_event_protected_tx(
    tx: &Transaction<'_>,
    aggregate_type: &str,
    aggregate_id: &str,
) -> Result<bool, StoreError> {
    let protected: i64 = match aggregate_type {
        "action" => tx.query_row(
            "SELECT COUNT(*) FROM actions WHERE action_id = ?1 AND state IN ('outcome_unknown', 'prepared', 'authorizing', 'approval_required', 'authorized', 'dispatching', 'in_flight', 'cancel_requested')",
            [aggregate_id],
            |r| r.get(0),
        ),
        "workflow_run" => tx.query_row(
            "SELECT COUNT(*) FROM workflow_runs WHERE run_id = ?1 AND state NOT IN ('succeeded', 'failed', 'cancelled')",
            [aggregate_id],
            |r| r.get(0),
        ),
        "mission" => tx.query_row(
            "SELECT COUNT(*) FROM missions WHERE mission_id = ?1 AND state NOT IN ('succeeded', 'failed', 'cancelled')",
            [aggregate_id],
            |r| r.get(0),
        ),
        "invocation" => tx.query_row(
            "SELECT COUNT(*) FROM invocations WHERE invocation_id = ?1 AND state NOT IN ('completed', 'failed', 'cancelled')",
            [aggregate_id],
            |r| r.get(0),
        ),
        _ => Ok(0),
    }
    .map_err(StoreError::from_rusqlite)?;
    Ok(protected > 0)
}

/// Résultat d'évaluation Q-12 pour les copies de documents connectés (`ASTRA-140`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectorObjectRetention {
    /// Aucun instantané connecteur ne référence cet objet.
    NotConnectorObject,
    /// Au moins une affectation active ou une portée dynamique incertaine protège cet objet.
    ProtectedActiveOrUncertain,
    /// Toutes les affectations/sources sont détachées/révoquées ; la rétention Q-12 part de cette
    /// date maximale (ms Unix).
    EligibleSinceMs(i64),
}

fn scope_descriptor_covers_resource(
    scope_json: Option<&str>,
    resource_id: &str,
    provider_object_id: &str,
    container_id: Option<&str>,
    parent_refs_json: &str,
) -> bool {
    let Some(raw) = scope_json else {
        return true;
    };
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(raw) else {
        // Couverture incertaine -> fail-closed (ASTRA-140).
        return true;
    };
    if map.is_empty() {
        return true;
    }
    let parents: Vec<String> =
        serde_json::from_str::<Vec<String>>(parent_refs_json).unwrap_or_default();
    let matches_id = |candidate: &str| -> bool {
        candidate == "*"
            || candidate == resource_id
            || candidate == provider_object_id
            || container_id.is_some_and(|c| c == candidate)
            || parents.iter().any(|p| p == candidate)
    };
    let mut saw_known_filter = false;
    for key in [
        "resource_ids",
        "root_ids",
        "folder_ids",
        "parent_ids",
        "container_ids",
    ] {
        if let Some(serde_json::Value::Array(arr)) = map.get(key) {
            saw_known_filter = true;
            if arr.iter().any(|v| v.as_str().is_some_and(matches_id)) {
                return true;
            }
        }
    }
    for key in [
        "root_id",
        "folder_id",
        "container_id",
        "parent_id",
        "database_id",
        "space_id",
        "resource_id",
        "provider_object_id",
    ] {
        if let Some(serde_json::Value::String(val)) = map.get(key) {
            saw_known_filter = true;
            if matches_id(val) {
                return true;
            }
        }
    }
    if let Some(serde_json::Value::String(kind)) = map.get("scope_kind")
        && matches!(kind.as_str(), "account" | "all" | "workspace" | "drive")
    {
        return true;
    }
    // Si aucun filtre connu ne permet de prouver l'exclusion -> fail-closed (couverture incertaine).
    !saw_known_filter
}

struct ConnectorSnapshotRetentionRow {
    snapshot_id: String,
    resource_id: String,
    account_id: String,
    observed_at_ms: i64,
    provider_object_id: String,
    container_id: Option<String>,
    parent_refs_json: String,
    res_access_state: String,
    res_updated_at_ms: i64,
    acc_state: String,
    acc_updated_at_ms: i64,
}

fn load_connector_snapshots_for_hash_tx(
    tx: &Transaction<'_>,
    object_hash: &str,
) -> Result<Vec<ConnectorSnapshotRetentionRow>, StoreError> {
    let mut snap_stmt = tx
        .prepare(
            "SELECT s.snapshot_id, s.resource_id, s.connector_account_id, s.observed_at_ms,
                    r.provider_object_id, r.container_id, r.parent_refs_json,
                    r.access_state, r.updated_at_ms,
                    a.state, a.updated_at_ms
             FROM connector_resource_snapshots s
             JOIN connector_resources r ON r.resource_id = s.resource_id
             JOIN connector_accounts a ON a.connector_account_id = s.connector_account_id
             WHERE s.content_hash = ?1",
        )
        .map_err(StoreError::from_rusqlite)?;
    snap_stmt
        .query_map([object_hash], |r| {
            Ok(ConnectorSnapshotRetentionRow {
                snapshot_id: r.get(0)?,
                resource_id: r.get(1)?,
                account_id: r.get(2)?,
                observed_at_ms: r.get(3)?,
                provider_object_id: r.get(4)?,
                container_id: r.get(5)?,
                parent_refs_json: r.get(6)?,
                res_access_state: r.get(7)?,
                res_updated_at_ms: r.get(8)?,
                acc_state: r.get(9)?,
                acc_updated_at_ms: r.get(10)?,
            })
        })
        .map_err(StoreError::from_rusqlite)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from_rusqlite)
}

struct ConnectorAssignmentRetentionRow {
    target_kind: String,
    resource_id: Option<String>,
    scope_json: Option<String>,
    pinned_snap: Option<String>,
    state: String,
    updated_at_ms: i64,
}

/// Évalue la protection et la date de départ de rétention Q-12 d'un objet référencé par des
/// instantanés F013 (`ASTRA-140`).
///
/// - Protège l'objet tant qu'une affectation directe, épinglée ou dynamique (`document_scope`) reste
///   active sur un compte/ressource non révoqué, ou lorsque la couverture de portée est incertaine.
/// - Pour un contenu partagé entre plusieurs ressources/affectations, attend la plus tardive des
///   dates effectives de retrait, déconnexion ou révocation observée.
pub(crate) fn evaluate_connector_object_retention_tx(
    tx: &Transaction<'_>,
    object_hash: &str,
) -> Result<ConnectorObjectRetention, StoreError> {
    let snaps = load_connector_snapshots_for_hash_tx(tx, object_hash)?;
    if snaps.is_empty() {
        return Ok(ConnectorObjectRetention::NotConnectorObject);
    }

    let mut latest_end_ms: Option<i64> = None;
    let mut assign_stmt = tx
        .prepare(
            "SELECT target_kind, resource_id, scope_descriptor_json, pinned_snapshot_id, state, updated_at_ms
             FROM connector_assignments
             WHERE connector_account_id = ?1",
        )
        .map_err(StoreError::from_rusqlite)?;

    for snap in &snaps {
        let acc_ended = matches!(snap.acc_state.as_str(), "disconnected" | "access_revoked");
        let res_revoked = snap.res_access_state == "revoked";
        let rows: Vec<ConnectorAssignmentRetentionRow> = assign_stmt
            .query_map([snap.account_id.as_str()], |r| {
                Ok(ConnectorAssignmentRetentionRow {
                    target_kind: r.get(0)?,
                    resource_id: r.get(1)?,
                    scope_json: r.get(2)?,
                    pinned_snap: r.get(3)?,
                    state: r.get(4)?,
                    updated_at_ms: r.get(5)?,
                })
            })
            .map_err(StoreError::from_rusqlite)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from_rusqlite)?;

        let mut matched_any = false;
        for row in rows {
            let covers = row.pinned_snap.as_deref() == Some(snap.snapshot_id.as_str())
                || (row.target_kind == "resource"
                    && row.resource_id.as_deref() == Some(snap.resource_id.as_str()))
                || (row.target_kind == "document_scope"
                    && scope_descriptor_covers_resource(
                        row.scope_json.as_deref(),
                        &snap.resource_id,
                        &snap.provider_object_id,
                        snap.container_id.as_deref(),
                        &snap.parent_refs_json,
                    ));
            if !covers {
                continue;
            }
            matched_any = true;
            if row.state == "active" && !acc_ended && !res_revoked {
                return Ok(ConnectorObjectRetention::ProtectedActiveOrUncertain);
            }
            let effective_end = if row.state != "active" {
                row.updated_at_ms
            } else if res_revoked {
                snap.res_updated_at_ms
            } else {
                snap.acc_updated_at_ms
            };
            latest_end_ms = Some(latest_end_ms.map_or(effective_end, |cur| cur.max(effective_end)));
        }

        if !matched_any {
            let fallback_end = if acc_ended {
                snap.acc_updated_at_ms
            } else if res_revoked {
                snap.res_updated_at_ms
            } else {
                snap.observed_at_ms
            };
            latest_end_ms = Some(latest_end_ms.map_or(fallback_end, |cur| cur.max(fallback_end)));
        }
    }

    Ok(match latest_end_ms {
        Some(ts) => ConnectorObjectRetention::EligibleSinceMs(ts),
        None => ConnectorObjectRetention::ProtectedActiveOrUncertain,
    })
}

pub(crate) fn is_connector_object_actively_assigned_tx(
    tx: &Transaction<'_>,
    object_hash: &str,
) -> Result<bool, StoreError> {
    Ok(matches!(
        evaluate_connector_object_retention_tx(tx, object_hash)?,
        ConnectorObjectRetention::ProtectedActiveOrUncertain
    ))
}

fn is_object_protected_tx(
    tx: &Transaction<'_>,
    object_hash: &str,
    keep_by_policy: bool,
) -> Result<bool, StoreError> {
    const PROTECTION_QUERIES: &[&str] = &[
        "SELECT COUNT(*) FROM object_pins
         WHERE state IN ('held', 'reconciling')
           AND (pin_kind = 'backup_barrier' OR object_hash = ?1)",
        "SELECT COUNT(*) FROM evidence
         WHERE object_hash = ?1 AND availability = 'available'",
        "SELECT COUNT(*) FROM workflow_versions
         WHERE content_hash = ?1 AND visibility = 'published'",
        "SELECT COUNT(*) FROM registry_versions
         WHERE content_hash = ?1 AND publication_state = 'published'",
        "SELECT COUNT(*) FROM automation_versions av
         JOIN registry_versions rv ON rv.registry_version_id = av.registry_version_id
         WHERE rv.publication_state = 'published'
           AND (av.content_hash = ?1 OR av.parameter_schema_hash = ?1)",
    ];
    if keep_by_policy {
        return Ok(true);
    }
    if is_connector_object_actively_assigned_tx(tx, object_hash)? {
        return Ok(true);
    }
    for sql in PROTECTION_QUERIES {
        let hits: i64 = tx
            .query_row(sql, [object_hash], |r| r.get(0))
            .map_err(StoreError::from_rusqlite)?;
        if hits > 0 {
            return Ok(true);
        }
    }

    let mut stmt = tx
        .prepare(
            "SELECT owner_kind, owner_id FROM object_references
             WHERE object_hash = ?1 AND state = 'live'",
        )
        .map_err(StoreError::from_rusqlite)?;
    let refs = stmt
        .query_map([object_hash], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(StoreError::from_rusqlite)?;
    let mut owners = Vec::new();
    for item in refs {
        owners.push(item.map_err(StoreError::from_rusqlite)?);
    }
    drop(stmt);

    for (owner_kind, owner_id) in owners {
        let locked: i64 = match owner_kind.as_str() {
            "workflow_run" | "run" => tx.query_row(
                "SELECT COUNT(*) FROM workflow_runs
                 WHERE run_id = ?1 AND state NOT IN ('succeeded', 'failed', 'cancelled')",
                [&owner_id],
                |r| r.get(0),
            ),
            "mission" => tx.query_row(
                "SELECT COUNT(*) FROM missions
                 WHERE mission_id = ?1 AND state NOT IN ('succeeded', 'failed', 'cancelled')",
                [&owner_id],
                |r| r.get(0),
            ),
            "invocation" => tx.query_row(
                "SELECT COUNT(*) FROM invocations
                 WHERE invocation_id = ?1 AND state NOT IN ('completed', 'failed', 'cancelled')",
                [&owner_id],
                |r| r.get(0),
            ),
            "action" => tx.query_row(
                "SELECT COUNT(*) FROM actions
                 WHERE action_id = ?1 AND state IN ('outcome_unknown', 'prepared', 'authorizing', 'approval_required', 'authorized', 'dispatching', 'in_flight', 'cancel_requested')",
                [&owner_id],
                |r| r.get(0),
            ),
            "evidence" => tx.query_row(
                "SELECT COUNT(*) FROM evidence
                 WHERE evidence_id = ?1 AND availability = 'available'",
                [&owner_id],
                |r| r.get(0),
            ),
            "workflow_version" | "skill_version" | "role_version" | "automation_version"
            | "pin" | "keep_by_policy" | "contract_proof" | "restore_import" => Ok(1),
            _ => Ok(0),
        }
        .map_err(StoreError::from_rusqlite)?;
        if locked > 0 {
            return Ok(true);
        }
    }

    Ok(false)
}

#[expect(
    clippy::too_many_lines,
    reason = "Exécution transactionnelle complète de purge Q-12 avec préavis, protections, sauvegardes affectées et piste retention_purges"
)]
pub(crate) fn tx_execute_retention_purge(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now_ms: TimestampMs,
    receipt_id: Option<ReceiptId>,
    purge_aggregate_id: Option<Uuid>,
    req: &RetentionPurgeRequest,
) -> Result<RetentionPurgeReport, StoreError> {
    let purge_id = purge_aggregate_id
        .unwrap_or_else(|| config.id_generator.new_uuid())
        .to_string();
    let policy = resolve_effective_retention_tx(tx, now_ms, &req.scope_kind, &req.scope_id)?;
    let clock_uncertain = config
        .clock_uncertain
        .load(std::sync::atomic::Ordering::Acquire);
    if clock_uncertain && req.is_automatic_sweep {
        return Ok(RetentionPurgeReport {
            purge_id,
            policy_version: policy.policy_version,
            suspended_clock_uncertain: true,
            events_tombstoned_count: 0,
            receipts_tombstoned_count: 0,
            objects_purged_count: 0,
            protected_skipped_count: 0,
            affected_backups: vec![],
            limitations: retention_limitations(),
            wal_checkpoint_truncated: false,
            wal_bytes_after: 0,
            executed_at_ms: now_ms,
        });
    }

    let mut protected_skipped_count = 0usize;
    let mut events_tombstoned_count = 0usize;

    let min_ev_days = i64::from(policy.events_min_days.max(7));
    let policy_ev_cutoff = now_ms
        .as_i64()
        .saturating_sub(min_ev_days.saturating_mul(86_400_000));
    let hard_min_ev_cutoff = now_ms
        .as_i64()
        .saturating_sub(EVENT_AND_INBOX_MIN_RETENTION_MS);
    let effective_ev_cutoff = match req.older_than_override_ms {
        Some(ov) => ov.as_i64().min(hard_min_ev_cutoff).min(policy_ev_cutoff),
        None => policy_ev_cutoff.min(hard_min_ev_cutoff),
    };

    // 1. Événements éligibles (>= max(7j, policy)) dont l'outbox est intégralement acked
    {
        let mut ev_stmt = tx
            .prepare(
                "SELECT event_id, aggregate_type, aggregate_id
                 FROM events
                 WHERE payload_state = 'full'
                   AND recorded_at_ms <= ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM outbox o
                       WHERE o.event_id = events.event_id AND o.state != 'acked'
                   )",
            )
            .map_err(StoreError::from_rusqlite)?;
        let rows = ev_stmt
            .query_map([effective_ev_cutoff], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(StoreError::from_rusqlite)?;
        let mut candidates = Vec::new();
        for item in rows {
            candidates.push(item.map_err(StoreError::from_rusqlite)?);
        }
        drop(ev_stmt);

        for (ev_id, agg_type, agg_id) in candidates {
            if is_event_protected_tx(tx, &agg_type, &agg_id)? {
                protected_skipped_count += 1;
                continue;
            }
            let updated = tx
                .execute(
                    "UPDATE events
                     SET payload_state = 'tombstone',
                         payload_json = '{\"tombstoned\":true}'
                     WHERE event_id = ?1 AND payload_state = 'full'",
                    [ev_id],
                )
                .map_err(StoreError::from_rusqlite)?;
            events_tombstoned_count += updated;
        }
    }

    // 2. Reçus de commandes expirés (sans jamais raccourcir `response_retained_until_ms` déjà promis !)
    let min_rcpt_cutoff = now_ms.as_i64().saturating_sub(
        i64::from(policy.command_receipts_min_days.max(7)).saturating_mul(86_400_000),
    );
    let receipts_tombstoned_count = tx
        .execute(
            "UPDATE command_receipts
             SET response_state = 'tombstone', response_json = NULL
             WHERE response_state = 'full'
               AND ?1 >= response_retained_until_ms
               AND committed_at_ms <= ?2",
            rusqlite::params![now_ms.as_i64(), min_rcpt_cutoff],
        )
        .map_err(StoreError::from_rusqlite)?;

    // 3. Artefacts / objets par classe Q-12 avec protections strictes
    let mut objects_purged_count = 0usize;
    {
        let mut obj_stmt = tx
            .prepare(
                "SELECT object_hash, object_generation, retention_class, keep_by_policy, created_at_ms
                 FROM object_records
                 WHERE state = 'live'",
            )
            .map_err(StoreError::from_rusqlite)?;
        let rows = obj_stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(StoreError::from_rusqlite)?;
        let mut obj_candidates = Vec::new();
        for item in rows {
            obj_candidates.push(item.map_err(StoreError::from_rusqlite)?);
        }
        drop(obj_stmt);

        for (obj_hash, generation, ret_class_s, keep_i64, created_at_ms) in obj_candidates {
            let class = RetentionClass::parse(&ret_class_s);
            let days = i64::from(policy.days_for_class(class));
            let class_cutoff = now_ms
                .as_i64()
                .saturating_sub(days.saturating_mul(86_400_000));
            match evaluate_connector_object_retention_tx(tx, &obj_hash)? {
                ConnectorObjectRetention::ProtectedActiveOrUncertain => {
                    protected_skipped_count += 1;
                    continue;
                }
                ConnectorObjectRetention::EligibleSinceMs(detached_at_ms) => {
                    let doc_days = i64::from(
                        policy
                            .document_copies_days
                            .max(policy.days_for_class(class)),
                    );
                    let doc_cutoff = now_ms
                        .as_i64()
                        .saturating_sub(doc_days.saturating_mul(86_400_000));
                    if detached_at_ms > doc_cutoff {
                        continue;
                    }
                }
                ConnectorObjectRetention::NotConnectorObject => {
                    if created_at_ms > class_cutoff {
                        continue;
                    }
                }
            }
            if is_object_protected_tx(tx, &obj_hash, keep_i64 != 0)? {
                protected_skipped_count += 1;
                continue;
            }
            tx.execute(
                "UPDATE object_references
                 SET state = 'tombstone', tombstone_reason = 'retention_q12'
                 WHERE object_hash = ?1 AND state = 'live'",
                [&obj_hash],
            )
            .map_err(StoreError::from_rusqlite)?;
            tx_prepare_object_deletion(
                tx,
                config.id_generator.as_ref(),
                now_ms,
                &PrepareObjectDeletionRequest {
                    object_hash: obj_hash.parse()?,
                    expected_generation: generation,
                    reason: format!("retention_q12:{purge_id}"),
                    decision_receipt_id: None,
                },
            )?;
            objects_purged_count += 1;
        }
    }

    // 4. Sauvegardes susceptibles de contenir encore ces octets.
    let mut affected_backups = Vec::new();
    {
        let mut bkp_stmt = tx
            .prepare(
                "SELECT backup_id, retention_tier, destination_path, created_at_ms
                 FROM backup_jobs
                 WHERE state IN ('complete', 'cleanup_pending')
                 ORDER BY created_at_ms DESC, backup_id ASC",
            )
            .map_err(StoreError::from_rusqlite)?;
        let rows = bkp_stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .map_err(StoreError::from_rusqlite)?;
        for item in rows {
            let (bid_s, tier_s, dst, cr) = item.map_err(StoreError::from_rusqlite)?;
            let tier = match tier_s.as_str() {
                "daily" => BackupRetentionTier::Daily,
                "weekly" => BackupRetentionTier::Weekly,
                _ => BackupRetentionTier::Manual,
            };
            affected_backups.push(AffectedBackupEntry {
                backup_id: bid_s.parse::<BackupId>()?,
                retention_tier: tier,
                destination_path: dst,
                created_at_ms: TimestampMs::new(cr),
                max_residual_days: None,
            });
        }
    }

    let limitations = retention_limitations();
    let effective_cutoffs_json = serde_json::json!({
        "events_cutoff_ms": effective_ev_cutoff,
        "command_receipts_min_days": policy.command_receipts_min_days,
        "tool_terminal_logs_days": policy.tool_terminal_logs_days,
        "model_payloads_days": policy.model_payloads_days,
        "browser_artifacts_days": policy.browser_artifacts_days,
        "dirty_captures_days": policy.dirty_captures_days,
        "automation_data_days": policy.automation_data_days,
        "document_copies_days": policy.document_copies_days,
        "export_artifacts_days": policy.export_artifacts_days,
        "logs_telemetry_days": policy.logs_telemetry_days,
    })
    .to_string();
    let backups_json = serde_json::to_string(&affected_backups)?;
    let limits_json = serde_json::to_string(&limitations)?;

    tx.execute(
        "INSERT INTO retention_purges
         (purge_id, policy_version, scope_kind, scope_id, reason, requested_by_actor,
          command_receipt_id, requested_older_than_ms, effective_cutoffs_json,
          events_tombstoned_count, receipts_tombstoned_count, objects_purged_count,
          protected_skipped_count, affected_backups_json, limitations_json,
          wal_checkpoint_truncated, executed_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 0, ?16)",
        rusqlite::params![
            purge_id,
            policy.policy_version,
            req.scope_kind,
            req.scope_id,
            req.reason,
            req.requested_by_actor,
            receipt_id.map(|r| r.to_string()),
            req.older_than_override_ms.map(|t| t.as_i64()),
            effective_cutoffs_json,
            i64::try_from(events_tombstoned_count).unwrap_or(i64::MAX),
            i64::try_from(receipts_tombstoned_count).unwrap_or(i64::MAX),
            i64::try_from(objects_purged_count).unwrap_or(i64::MAX),
            i64::try_from(protected_skipped_count).unwrap_or(i64::MAX),
            backups_json,
            limits_json,
            now_ms.as_i64(),
        ],
    )
    .map_err(StoreError::from_rusqlite)?;

    Ok(RetentionPurgeReport {
        purge_id,
        policy_version: policy.policy_version,
        suspended_clock_uncertain: false,
        events_tombstoned_count,
        receipts_tombstoned_count,
        objects_purged_count,
        protected_skipped_count,
        affected_backups,
        limitations,
        wal_checkpoint_truncated: false,
        wal_bytes_after: 0,
        executed_at_ms: now_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StoreConfig, UnleashStore};
    use unleash_testkit::local_test_dir;

    #[test]
    fn q08_deterministic_aggregate_uuid_preserves_uuid_and_normalizes_prefixed_ids() {
        let exact = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0001);
        assert_eq!(deterministic_aggregate_uuid(&exact.to_string()), exact);
        assert_eq!(
            deterministic_aggregate_uuid("snap-test-1"),
            deterministic_aggregate_uuid("snap-test-1")
        );
        assert_ne!(
            deterministic_aggregate_uuid("snap-test-1"),
            deterministic_aggregate_uuid("gen-test-1")
        );
    }

    #[test]
    fn q08_read_events_handles_preexisting_non_uuid_aggregate_and_correlation_ids() {
        let dir = local_test_dir("q08-events-legacy").unwrap();
        let store = UnleashStore::open(StoreConfig::new(dir.path())).unwrap();
        let initial = store.latest_event_cursor().unwrap();
        let ev_id = Uuid::from_u128(0x0000_0000_0000_0000_0000_0000_0000_9008);
        store
            .execute_in_writer_tx(crate::WriteCriticality::Normal, move |tx, now| {
                let daemon = crate::commands::read_daemon_state_conn(tx)?;
                let hash = Sha256Digest::from_bytes(b"{}").as_prefixed_str();
                tx.execute(
                    "INSERT INTO events(
                        event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
                        event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
                        recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
                        causation_kind, causation_id, correlation_id
                     ) VALUES(
                        ?1, ?2, 'source_snapshot', 'snap-legacy', 1, 0,
                        'SourceSnapshotCaptured', 1, NULL, 'uid:1000', 'uid:1000', ?3,
                        ?3, '{\"snapshot_id\":\"snap-legacy\"}', 'full', ?4, 'project',
                        'external', 'snap-legacy', 'global'
                     )",
                    rusqlite::params![
                        ev_id.to_string(),
                        daemon.stream_id.to_string(),
                        now.as_i64(),
                        hash,
                    ],
                )?;
                Ok(())
            })
            .unwrap();
        let outcome = store
            .read_events(initial.stream_id, initial.sequence, 16, None)
            .unwrap();
        let ReadEventsOutcome::Events { events, .. } = outcome else {
            panic!("attendu ReadEventsOutcome::Events");
        };
        let ev = events.iter().find(|e| e.event_id == ev_id).unwrap();
        assert_eq!(ev.aggregate_id, deterministic_aggregate_uuid("snap-legacy"));
        assert_eq!(ev.correlation_id, deterministic_aggregate_uuid("global"));
        assert_eq!(
            ev.payload.get("snapshot_id").and_then(|v| v.as_str()),
            Some("snap-legacy")
        );
    }
}
