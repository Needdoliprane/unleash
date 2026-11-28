// SPDX-License-Identifier: Apache-2.0
//! Événements système de reprise et de changement de mode du daemon.

use unleash_domain::{Revision, Sequence, TimestampMs};
use unleash_protocol::{
    EventCausation, EventCausationKind, EventEnvelope, Sensitivity, canonical_sha256,
};
use uuid::Uuid;

use crate::StoreError;

/// Insère un événement système v1 dans la transaction du demandeur.
///
/// # Errors
/// Retourne l'erreur de sérialisation, de hachage ou d'écriture.
#[expect(
    clippy::too_many_arguments,
    reason = "Insertion directe dans events satisfaisant toutes les colonnes STRICT du schéma"
)]
pub(super) fn insert_system_event_tx(
    tx: &rusqlite::Transaction<'_>,
    event_id: Uuid,
    stream_id: unleash_domain::StreamId,
    aggregate_type: &str,
    aggregate_id: Uuid,
    aggregate_revision: Revision,
    event_ordinal: i64,
    event_type: &str,
    project_id: Option<unleash_domain::ProjectId>,
    actor_ref: &str,
    correlation_id: Uuid,
    causation_kind: EventCausationKind,
    causation_id: &str,
    payload: serde_json::Map<String, serde_json::Value>,
    sensitivity: Sensitivity,
    now_ms: TimestampMs,
) -> Result<EventEnvelope, StoreError> {
    let payload_json = serde_json::to_string(&payload)?;
    let payload_hash = canonical_sha256(&payload)?;
    let caus_kind_str = match causation_kind {
        EventCausationKind::Event => "event",
        EventCausationKind::Action => "action",
        EventCausationKind::Timer => "timer",
        EventCausationKind::External | EventCausationKind::Command | _ => "external",
    };
    let sens_str = match sensitivity {
        Sensitivity::Public => "public",
        Sensitivity::Project => "project",
        Sensitivity::Confidential => "confidential",
        Sensitivity::Restricted | _ => "restricted",
    };

    tx.execute(
        "INSERT INTO events
         (event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
          event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms, recorded_at_ms,
          payload_json, payload_state, payload_hash, sensitivity, command_actor_id, command_id,
          causation_kind, causation_id, causation_receipt_id, correlation_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9, ?9, ?10, ?10, ?11, 'full', ?12, ?13, NULL, NULL, ?14, ?15, NULL, ?16)",
        rusqlite::params![
            event_id.to_string(),
            stream_id.to_string(),
            aggregate_type,
            aggregate_id.to_string(),
            i64::try_from(aggregate_revision.as_u64()).unwrap_or(1),
            event_ordinal,
            event_type,
            project_id.map(|p| p.to_string()),
            actor_ref,
            now_ms.as_i64(),
            payload_json,
            payload_hash.as_prefixed_str(),
            sens_str,
            caus_kind_str,
            causation_id,
            correlation_id.to_string(),
        ],
    )?;

    let seq = u64::try_from(tx.last_insert_rowid()).unwrap_or(1);
    let ts = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms.as_i64())
        .unwrap_or(chrono::DateTime::UNIX_EPOCH);

    Ok(EventEnvelope {
        event_id,
        stream_id,
        sequence: Sequence::new(seq),
        event_type: event_type.to_owned(),
        schema_version: 1,
        occurred_at: ts,
        recorded_at: ts,
        project_id,
        aggregate_id,
        aggregate_revision,
        actor_ref: actor_ref.to_owned(),
        correlation_id,
        causation: EventCausation {
            kind: causation_kind,
            id: causation_id.to_owned(),
        },
        command_id: None,
        payload_hash,
        payload,
        sensitivity,
    })
}
