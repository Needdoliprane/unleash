// SPDX-License-Identifier: Apache-2.0
//! Authenticate the native start through its immutable, attempt-bound journal chain.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use unleash_domain::{
    AttemptId, AuthorityGeneration, DaemonEpoch, Fence, InvocationId, LeaseId, ReservationId,
    Sequence,
};
use unleash_protocol::canonical_sha256;

use super::{LedgerProcessIdentity, ReconcilingInvocationTarget};
use crate::StoreError;

pub(super) struct Binding<'a> {
    pub invocation: InvocationId,
    pub attempt: AttemptId,
    pub reservation: ReservationId,
    pub lease: LeaseId,
    pub authority: AuthorityGeneration,
    pub epoch: DaemonEpoch,
    pub fence: Fence,
    pub boot: &'a str,
}

impl LedgerProcessIdentity {
    pub(super) fn matches(&self, target: &ReconcilingInvocationTarget) -> bool {
        self.start_sequence == target.start_sequence
            && self.never_started == target.never_started
            && self.pid == target.pid
            && self.owner_uid == target.owner_uid
            && self.process_boot_identity == target.process_boot_identity
            && self.start_identity == target.start_identity
            && self.exit_observed_in_ledger == target.exit_observed_in_ledger
            && self.exit_code == target.exit_code
            && self.exit_signal == target.exit_signal
    }
}

struct Event {
    sequence: i64,
    payload: Value,
}

fn event(
    conn: &Connection,
    binding: &Binding<'_>,
    kind: &str,
    sequence: Option<i64>,
) -> Result<Option<Event>, StoreError> {
    let row: Option<(i64, String, String, String, i64, i64)> = conn
        .query_row(
            "SELECT sequence,payload_json,payload_hash,payload_state,schema_version,event_ordinal
         FROM events WHERE aggregate_type='invocation' AND aggregate_id=?1 AND event_type=?2
           AND stream_id=(SELECT stream_id FROM daemon_state WHERE singleton=1)
           AND (?3 IS NULL OR sequence=?3) ORDER BY sequence DESC LIMIT 1",
            params![binding.invocation.to_string(), kind, sequence],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((sequence, raw, hash, state, schema, ordinal)) = row else {
        return Ok(None);
    };
    let Ok(payload) = serde_json::from_str::<Value>(&raw) else {
        return Ok(None);
    };
    if state != "full"
        || schema != 1
        // Admission can share an aggregate revision with an earlier event.
        // Its exact sequence, type, digest and attempt binding still authenticate it.
        || (ordinal != 0 && kind != "InvocationAdmitted")
        || canonical_sha256(&payload)?.to_string() != hash
    {
        return Ok(None);
    }
    Ok(Some(Event { sequence, payload }))
}

fn bound(payload: &Value, b: &Binding<'_>, with_authority: bool) -> bool {
    payload.get("attempt_id") == Some(&json!(b.attempt))
        && payload.get("reservation_id") == Some(&json!(b.reservation))
        && payload.get("lease_id") == Some(&json!(b.lease))
        && payload.get("fence") == Some(&json!(b.fence))
        && (!with_authority
            || (payload.get("authority_generation") == Some(&json!(b.authority))
                && payload.get("daemon_epoch") == Some(&json!(b.epoch))))
}

pub(super) fn load(
    conn: &Connection,
    b: &Binding<'_>,
) -> Result<LedgerProcessIdentity, StoreError> {
    let unknown = LedgerProcessIdentity::default();
    let Some(reconciliation) = event(conn, b, "InvocationReconciling", None)? else {
        return Ok(unknown);
    };
    if !bound(&reconciliation.payload, b, true) {
        return Ok(unknown);
    }
    let Some(sequence) = reconciliation
        .payload
        .get("start_sequence")
        .and_then(Value::as_i64)
    else {
        return never_started(conn, b, reconciliation.sequence);
    };
    if sequence <= 0 || sequence >= reconciliation.sequence {
        return Ok(unknown);
    }
    let Some(start) = event(conn, b, "InvocationStarted", Some(sequence))? else {
        return Ok(unknown);
    };
    if !bound(&start.payload, b, true) {
        return Ok(unknown);
    }
    let Some(prepared_sequence) = start
        .payload
        .get("prepared_sequence")
        .and_then(Value::as_i64)
    else {
        return Ok(unknown);
    };
    if prepared_sequence <= 0 || prepared_sequence >= sequence {
        return Ok(unknown);
    }
    let Some(prepared) = event(
        conn,
        b,
        "InvocationWorkerLaunchPrepared",
        Some(prepared_sequence),
    )?
    else {
        return Ok(unknown);
    };
    if !bound(&prepared.payload, b, true)
        || [
            "context_manifest_id",
            "context_manifest_digest",
            "scope_id",
            "scope_revision",
        ]
        .iter()
        .any(|key| {
            start.payload.get(key).is_none() || start.payload.get(key) != prepared.payload.get(key)
        })
    {
        return Ok(unknown);
    }
    identity_from_start(conn, b, &start, &reconciliation)
}

fn identity_from_start(
    conn: &Connection,
    b: &Binding<'_>,
    start: &Event,
    reconciliation: &Event,
) -> Result<LedgerProcessIdentity, StoreError> {
    let unknown = LedgerProcessIdentity::default();
    let Some(identity) = start.payload.get("process_identity") else {
        return Ok(unknown);
    };
    if reconciliation
        .payload
        .get("process_identity")
        .is_some_and(|value| value != identity)
    {
        return Ok(unknown);
    }
    let pid = identity
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v > 0);
    let uid = identity
        .get("owner_uid")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let boot = identity.get("boot_identity").and_then(Value::as_str);
    let started = identity
        .get("start_identity")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty());
    let owner: i64 = conn.query_row(
        "SELECT owner_uid FROM daemon_state WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    if pid.is_none()
        || uid.map(i64::from) != Some(owner)
        || boot != Some(b.boot)
        || started.is_none()
    {
        return Ok(unknown);
    }
    Ok(LedgerProcessIdentity {
        start_sequence: u64::try_from(start.sequence).ok().map(Sequence::new),
        never_started: false,
        pid,
        owner_uid: uid,
        process_boot_identity: boot.map(str::to_owned),
        start_identity: started.map(str::to_owned),
        exit_observed_in_ledger: reconciliation
            .payload
            .get("process_exit_observed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        exit_code: reconciliation
            .payload
            .get("exit_code")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok()),
        exit_signal: reconciliation
            .payload
            .get("exit_signal")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok()),
    })
}

fn never_started(
    conn: &Connection,
    b: &Binding<'_>,
    reconciliation: i64,
) -> Result<LedgerProcessIdentity, StoreError> {
    let unknown = LedgerProcessIdentity::default();
    let Some(admission) = event(conn, b, "InvocationAdmitted", None)? else {
        return Ok(unknown);
    };
    if !bound(&admission.payload, b, false) || admission.sequence >= reconciliation {
        return Ok(unknown);
    }
    let launched: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM events WHERE aggregate_type='invocation' AND aggregate_id=?1
         AND sequence>?2 AND event_type IN ('InvocationWorkerLaunchPrepared','InvocationStarted'))",
        params![b.invocation.to_string(), admission.sequence],
        |row| row.get(0),
    )?;
    if launched {
        return Ok(unknown);
    }
    Ok(LedgerProcessIdentity {
        never_started: true,
        ..unknown
    })
}
