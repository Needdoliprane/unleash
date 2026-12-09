// SPDX-License-Identifier: Apache-2.0
//! Reacquisition after an exactly attributed held lease expires in the same incarnation.
//! Expiration is certified by the daemon writer; it is not a native retirement.
use super::{
    ControlLease, TerminalAllocationRecord, TerminalControlObservation, TerminalControlRecord,
    TerminalControlState, control_lease, integer, invalid, stale,
};
use crate::{DaemonStateRow, StoreConfig, StoreError};
use rusqlite::{Connection, Transaction, params};
use unleash_domain::TimestampMs;
use unleash_protocol::{ExpiredControlSource, canonical_sha256};

fn guard_source(
    conn: &Connection,
    d: &DaemonStateRow,
    allocation: &TerminalAllocationRecord,
) -> Result<(), StoreError> {
    let c = &allocation.context;
    super::terminal_renewal::guard_pending(conn, c.terminal_id)?;
    let live: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM terminal_sessions s JOIN processes p ON p.process_id=s.process_id WHERE s.terminal_id=?1 AND p.process_id=?2 AND p.process_run_uuid=?3 AND p.state='live' AND s.state IN ('ready','busy','detached'))",
        params![c.terminal_id.to_string(),c.process_id.to_string(),c.process_run_uuid.to_string()],
        |row| row.get(0),
    )?;
    let pending_input: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM terminal_input_intents WHERE terminal_id=?1 AND state IN ('prepared','write_resolved','outcome_unknown'))",
        [c.terminal_id.to_string()],
        |row| row.get(0),
    )?;
    if !live || pending_input {
        return Err(stale(
            "expired terminal control requires a live unquarantined source",
        ));
    }
    for id in [
        c.host_reservation_id,
        c.child_reservation_id,
        c.pty_reservation_id,
    ] {
        let held: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM capacity_reservations WHERE reservation_id=?1 AND state='held' AND authority_generation=?2 AND daemon_epoch=?3)",
            params![id.to_string(),d.authority_generation.to_string(),integer(d.daemon_epoch.as_u64())?],
            |row| row.get(0),
        )?;
        if !held {
            return Err(stale(
                "expired terminal control requires its original held reservations",
            ));
        }
    }
    Ok(())
}

pub(super) fn prepare_source(
    tx: &Transaction<'_>,
    d: &DaemonStateRow,
    now: TimestampMs,
    allocation: &TerminalAllocationRecord,
    previous: &ControlLease,
) -> Result<Option<ExpiredControlSource>, StoreError> {
    if previous.daemon_epoch != d.daemon_epoch
        || previous.state != "held"
        || previous.expires_at_ms > now
    {
        return Ok(None);
    }
    guard_source(tx, d, allocation)?;
    Ok(Some(ExpiredControlSource {
        previous_lease_id: previous.lease_id,
        previous_epoch: previous.daemon_epoch,
        previous_fence: previous.fence,
        expires_at_ms: previous.expires_at_ms,
        observed_at_ms: now,
    }))
}

pub(super) fn validate_source(
    conn: &Connection,
    d: &DaemonStateRow,
    now: TimestampMs,
    record: &TerminalControlRecord,
) -> Result<(), StoreError> {
    let c = &record.context;
    let Some(source) = &c.expired_control else {
        return Ok(());
    };
    let previous = control_lease(conn, c.previous_lease_id)?;
    let expected_state = if record.state == TerminalControlState::Prepared {
        "held"
    } else {
        "revoked"
    };
    if c.release_source.is_some()
        || c.previous_lease_id != source.previous_lease_id
        || c.previous_epoch != source.previous_epoch
        || c.previous_fence != source.previous_fence
        || c.daemon_epoch != c.previous_epoch
        || d.daemon_epoch != c.daemon_epoch
        || source.observed_at_ms < source.expires_at_ms
        || source.observed_at_ms > now
        || previous.expires_at_ms != source.expires_at_ms
        || previous.state != expected_state
        || c.next_lease_id == c.previous_lease_id
        || c.next_fence <= c.previous_fence
    {
        return Err(stale(
            "expired terminal control source differs from the accepted lease",
        ));
    }
    let allocation = super::read_conn(conn, c.terminal_id)?
        .ok_or_else(|| invalid("expired terminal launch missing"))?;
    guard_source(conn, d, &allocation)
}

pub(super) fn validate_ack(
    conn: &Connection,
    config: &StoreConfig,
    record: &TerminalControlRecord,
    observation: &TerminalControlObservation,
) -> Result<(), StoreError> {
    let c = &record.context;
    let Some(source) = &c.expired_control else {
        return Ok(());
    };
    if config
        .clock_uncertain
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(stale("expired terminal control clock uncertain"));
    }
    let hash = observation.transfer_ack_digest;
    let published: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM object_references f JOIN object_records o ON o.object_hash=f.object_hash WHERE f.owner_kind='terminal_expired_control_ack' AND f.owner_id=?1 AND f.source_field=?2 AND f.object_hash=?3 AND f.state='live' AND o.state='live')",
        params![c.action_id.to_string(),observation.dispatch_id.to_string(),hash.to_string()],
        |row| row.get(0),
    )?;
    if !published {
        return Err(StoreError::EvidenceUnavailable(
            "native expired-control ACK is not published".into(),
        ));
    }
    let bytes =
        crate::objects::read_verified_evidence_bytes_bounded(conn, config, hash, 2 * 1024 * 1024)?;
    let ack: super::terminal_control_history::HistoricalTransferAck =
        serde_json::from_slice(&bytes)?;
    let h = &ack.header;
    let sequence: i64 = conn.query_row(
        "SELECT input_seq FROM terminal_sessions WHERE terminal_id=?1 AND process_id=?2",
        params![c.terminal_id.to_string(), c.process_id.to_string()],
        |row| row.get(0),
    )?;
    if canonical_sha256(&ack)? != hash
        || ack.expired_control.as_ref() != Some(source)
        || h.protocol_version != unleash_protocol::HOST_PROTOCOL_VERSION
        || h.action_id != c.action_id
        || h.command_id != c.command_id
        || h.payload_hash != record.context_digest
        || h.process_run_uuid != c.process_run_uuid
        || h.authority_generation != c.authority_generation
        || h.daemon_epoch != c.daemon_epoch
        || h.resource_fence != c.next_fence
        || ack.dispatch_id != observation.dispatch_id
        || ack.initial_context_digest != c.initial_context_digest
        || ack.os_identity != c.expected_os_identity
        || ack.effective_environment_digest != observation.effective_environment_digest
        || ack.durable_log_seq != observation.durable_log_seq
        || ack.last_confirmed_input_seq != observation.last_confirmed_input_seq
        || u64::try_from(sequence).ok() != Some(ack.last_confirmed_input_seq)
        || ack.unknown_input_seqs != observation.unknown_input_seqs
        || !ack.unknown_input_seqs.is_empty()
    {
        return Err(invalid(
            "native expired-control ACK differs from the accepted intent",
        ));
    }
    let allocation = super::read_conn(conn, c.terminal_id)?
        .ok_or_else(|| invalid("expired terminal launch missing"))?;
    if observation.effective_environment_digest
        != super::terminal_control_history::observed_launch_environment(
            conn,
            config,
            record,
            &allocation,
        )?
    {
        return Err(invalid(
            "expired terminal environment differs from the observed launch",
        ));
    }
    Ok(())
}
