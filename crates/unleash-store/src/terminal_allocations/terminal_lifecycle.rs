// SPDX-License-Identifier: Apache-2.0
//! Physical resource retirement after a completely observed `StopProcess`.
//! This is an internal observation port, never a public command or control grant.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::json;
use unleash_domain::{AuthorityGeneration, HostId, ProcessRunUuid, Revision, TerminalId};
use unleash_protocol::EventCursor;

use super::{
    TerminalAllocationRecord, TerminalAllocationScope, TerminalAllocationState, invalid, read_conn,
};
use crate::{StoreError, UnleashStore, WriteCriticality};

/// Native proof supplied only after the daemon has verified the registered
/// host identity is no longer alive and its durable spool is intact.
#[derive(Debug, Clone, Serialize)]
pub struct TerminalHostExitObservation {
    /// Current authority, checked again by the writer.
    pub authority_generation: AuthorityGeneration,
    /// Exact retained terminal generation.
    pub terminal_id: TerminalId,
    /// Exact physical run, never just a PID.
    pub process_run_uuid: ProcessRunUuid,
    /// Registered native host.
    pub host_id: HostId,
    /// PID of the verified former host.
    pub host_pid: u32,
    /// Boot identity of that host.
    pub host_boot_identity: String,
    /// Start identity of that host.
    pub host_start_identity: String,
}

impl UnleashStore {
    /// Inspect fully stopped terminal generations still holding their native
    /// allocation. Partial/unknown stops and unrelated incarnations are excluded.
    ///
    /// # Errors
    /// Returns storage or malformed durable-context errors.
    pub fn stopped_terminal_host_candidates(
        &self,
    ) -> Result<Vec<TerminalAllocationRecord>, StoreError> {
        self.read_snapshot(|conn, _| {
            let ids = {
                let mut statement = conn.prepare(
                    "SELECT t.terminal_id FROM terminal_allocations t
                     JOIN processes p ON p.process_id=t.process_id AND p.process_run_uuid=t.process_run_uuid
                     WHERE t.state='launch_resolved' AND p.state='exited' ORDER BY t.terminal_id",
                )?;
                statement.query_map([], |row| row.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            let mut candidates = Vec::new();
            for id in ids {
                if let Some(record) = read_conn(conn, id.parse()?)?
                    && stop_source(conn, &record)?.is_some()
                {
                    candidates.push(record);
                }
            }
            Ok(candidates)
        })
    }

    /// Retire the exact allocation, its three physical holds and no historical
    /// receipt, process, session or output. The writer rechecks the complete
    /// stop and resource ownership after native extinction has been observed.
    ///
    /// # Errors
    /// Refuses stale lineage/incarnation, partial stops and altered ownership.
    #[expect(
        clippy::too_many_lines,
        reason = "Cohesive terminal lifecycle ownership and conservation witness"
    )]
    pub fn record_terminal_host_exit(
        &self,
        observation: TerminalHostExitObservation,
    ) -> Result<Option<EventCursor>, StoreError> {
        if observation.host_pid == 0
            || observation.host_boot_identity.is_empty()
            || observation.host_start_identity.is_empty()
        {
            return Err(invalid("terminal host exit identity is incomplete"));
        }
        let record = self
            .inspect_terminal_allocation_snapshot(observation.terminal_id)?
            .value
            .ok_or_else(|| invalid("stopped terminal allocation missing"))?;
        validate_key(&record, &observation)?;
        if record.state == TerminalAllocationState::Retired {
            return Ok(None);
        }
        let stop_event = self
            .read_snapshot(|conn, _| stop_source(conn, &record))?
            .ok_or_else(|| invalid("terminal has no complete exact stop observation"))?;
        let proof = json!({
            "schema_version":1,"kind":"stopped_terminal_host_disposition",
            "context_digest":record.context_digest,"action_id":record.context.action_id,
            "dispatch_id":record.dispatch_id,"stop_event_id":stop_event,
            "host_exit_observation":observation,
        });
        let bytes = unleash_protocol::canonicalize_to_vec(&proof)?;
        let prepared = self.prepare_object(crate::PrepareObjectRequest {
            object_hash: unleash_domain::Sha256Digest::from_bytes(&bytes),
            byte_length: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            media_type: "application/json".into(),
            owner_kind: "terminal_disposition_observation".into(),
            owner_id: observation.terminal_id.to_string(),
        })?;
        let pin = prepared.pin_id.clone();
        if let Err(error) = self.write_prepared_object_bytes(&prepared, &bytes) {
            if self.release_pin(&pin).is_err() {
                tracing::warn!("Unwritten stopped host observation pin could not be released");
            }
            return Err(error);
        }
        let config = self.config().clone();
        let result = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = crate::commands::read_daemon_state_conn(tx)?;
            if daemon.authority_generation != observation.authority_generation {
                return Err(invalid("terminal host exit authority changed"));
            }
            let current = read_conn(tx, observation.terminal_id)?
                .ok_or_else(|| invalid("stopped allocation disappeared"))?;
            validate_key(&current, &observation)?;
            if current.state == TerminalAllocationState::Retired {
                return Ok(None);
            }
            if current.revision != record.revision || current.context_digest != record.context_digest
                || stop_source(tx, &current)?.as_deref() != Some(stop_event.as_str())
            {
                return Err(invalid("terminal stop or allocation changed during native retirement"));
            }
            let c = &current.context;
            // Bind every released row to the immutable launch and its actual pool.
            for ((pool, kind), reservation) in super::pool_bindings(&c.preparation.auxiliary)
                .into_iter().zip([c.host_reservation_id,c.child_reservation_id,c.pty_reservation_id])
            {
                let (owner_type, owner_id) = if kind == "pty" {
                    ("terminal",c.terminal_id.to_string())
                } else { ("process",c.process_id.to_string()) };
                let state: Option<String> = tx.query_row(
                    "SELECT state FROM capacity_reservations WHERE reservation_id=?1
                     AND pool_id=?2 AND owner_type=?3 AND owner_id=?4 AND amount=1
                     AND authority_generation=?5",
                    params![reservation.to_string(),pool.to_string(),owner_type,owner_id,c.authority_generation.to_string()],
                    |row|row.get(0),
                ).optional()?;
                if !matches!(state.as_deref(),Some("held"|"reconciling"|"released")) {
                    return Err(invalid("terminal physical reservation identity differs"));
                }
            }
            tx.execute(
                "INSERT INTO principals(principal_id,principal_kind,actor_id,state,created_at_ms)
                 VALUES(?1,'system',?1,'active',?2) ON CONFLICT(principal_id) DO NOTHING",
                params![super::DISPOSITION_PRODUCER_ID,now.as_i64()],
            )?;
            crate::objects::tx_publish_object_reference(tx,&*config.id_generator,now,
                &crate::PublishObjectReferenceRequest {
                    pin_id:prepared.pin_id.clone(),object_hash:prepared.object_hash,
                    object_generation:prepared.object_generation,
                    owner_kind:"terminal_disposition_observation".into(),
                    owner_id:c.terminal_id.to_string(),source_field:"stopped_host_exit".into(),
                })?;
            // The same deterministic observation may have been prepared by a
            // daemon which crashed before committing retirement. Its retained
            // preparation pins are now redundant; keep the published reference.
            tx.execute(
                "UPDATE object_pins SET state='released',released_at_ms=?1
                 WHERE pin_kind='preparation' AND owner_kind='terminal_disposition_observation'
                 AND owner_id=?2 AND authority_generation=?3 AND object_hash=?4
                 AND object_generation=?5 AND state IN ('held','reconciling')",
                params![now.as_i64(),c.terminal_id.to_string(),c.authority_generation.to_string(),
                    prepared.object_hash.to_string(),prepared.object_generation],
            )?;
            let evidence = config.id_generator.new_uuid().to_string();
            tx.execute(
                "INSERT INTO terminal_disposition_observations
                 (evidence_id,terminal_id,context_digest,observation_object_hash,dispatch_id)
                 VALUES(?1,?2,?3,?4,?5)",
                params![evidence,c.terminal_id.to_string(),current.context_digest.to_string(),
                    prepared.object_hash.to_string(),current.dispatch_id.map(|id|id.to_string())],
            )?;
            tx.execute(
                "INSERT INTO evidence(evidence_id,kind,action_id,snapshot_ref,object_hash,producer_id,
                 observed_at_ms,schema_version,availability) VALUES(?1,'observation',?2,?3,?4,?5,?6,1,'available')",
                params![evidence,c.action_id.to_string(),format!("terminal-disposition:v1:{}",current.context_digest),
                    prepared.object_hash.to_string(),super::DISPOSITION_PRODUCER_ID,now.as_i64()],
            )?;
            let changed = tx.execute(
                "UPDATE terminal_allocations SET state='retired',revision=revision+1,
                 retirement_evidence_id=?2,retired_at_ms=?3
                 WHERE terminal_id=?1 AND state='launch_resolved' AND revision=?4",
                params![c.terminal_id.to_string(),evidence,now.as_i64(),super::integer(current.revision.as_u64())?],
            )?;
            if changed != 1 { return Err(invalid("terminal retirement lost allocation ownership")); }
            super::release_held_terminal_reservations(tx,now,c)?;
            let TerminalAllocationScope::ProjectConfiguration {project_id,..}=c.preparation.scope;
            let revision:i64=tx.query_row(
                "SELECT COALESCE(MAX(aggregate_revision),0)+1 FROM events
                 WHERE aggregate_type='terminal_allocation' AND aggregate_id=?1",
                [c.terminal_id.to_string()],|row|row.get(0))?;
            let cursor = crate::mechanical_replay::append_internal_event(tx,&config,&daemon,now,
                "terminal_allocation",c.terminal_id.as_uuid(),Revision::new(u64::try_from(revision).unwrap_or(u64::MAX)),
                Some(project_id),"TerminalCapacityReleased",&json!({
                    "terminal_id":c.terminal_id,"process_id":c.process_id,"process_run_uuid":c.process_run_uuid,
                    "host_id":c.host_id,"context_digest":current.context_digest,"stop_event_id":stop_event,
                    "evidence_id":evidence,"host_exit_observation":observation,
                    "host_reservation_id":c.host_reservation_id,"child_reservation_id":c.child_reservation_id,
                    "pty_reservation_id":c.pty_reservation_id,
                }))?;
            config.cutpoints.hit(crate::StoreCutpoint::C1BeforeCommandCommit)?;
            Ok(Some(cursor))
        });
        if !matches!(result, Ok(Some(_))) && self.release_pin(&pin).is_err() {
            tracing::warn!("Uncommitted stopped host observation pin could not be released");
        }
        result
    }
}

fn validate_key(
    record: &TerminalAllocationRecord,
    observation: &TerminalHostExitObservation,
) -> Result<(), StoreError> {
    let c = &record.context;
    if c.authority_generation != observation.authority_generation
        || c.process_run_uuid != observation.process_run_uuid
        || c.host_id != observation.host_id
    {
        return Err(invalid("terminal host exit incarnation differs"));
    }
    Ok(())
}

fn stop_source(
    conn: &Connection,
    record: &TerminalAllocationRecord,
) -> Result<Option<String>, StoreError> {
    let c = &record.context;
    if record.state != TerminalAllocationState::LaunchResolved {
        return Ok(None);
    }
    conn.query_row(
        "SELECT e.event_id FROM terminal_sessions s
         JOIN processes p ON p.process_id=s.process_id
         JOIN actions a ON a.action_id=p.action_id
         JOIN daemon_state d ON d.singleton=1
         JOIN resource_leases l ON l.lease_id=s.lease_id
         JOIN resource_leases initial ON initial.lease_id=?6
         JOIN events e ON e.event_id=(SELECT event_id FROM events WHERE aggregate_type='process'
            AND aggregate_id=p.process_id AND event_type='ProcessStopObserved' ORDER BY sequence DESC LIMIT 1)
         WHERE s.terminal_id=?1 AND p.process_id=?2 AND p.process_run_uuid=?3
         AND p.host_id=?4 AND p.action_id=?5 AND p.authority_generation=d.authority_generation
         AND p.authority_generation=?7 AND a.state='observed_success'
         AND p.state='exited' AND s.state='exited'
         AND l.state='released' AND l.resource_kind='terminal' AND l.resource_key=initial.resource_key
         AND l.owner_type='principal' AND l.owner_id=?8 AND l.authority_generation=d.authority_generation
         AND json_extract(e.payload_json,'$.process_run_uuid')=p.process_run_uuid
         AND json_extract(e.payload_json,'$.direct_exit_observed')=1
         AND json_extract(e.payload_json,'$.confirmed_group_clear')=1
         AND json_array_length(e.payload_json,'$.remaining_group_pids')=0
         AND json_array_length(e.payload_json,'$.detached_or_unknown_descendants')=0
         AND EXISTS(SELECT 1 FROM events intent WHERE intent.aggregate_type='process'
             AND intent.aggregate_id=p.process_id AND intent.event_type='ProcessStopRequested'
             AND json_extract(intent.payload_json,'$.process_run_uuid')=p.process_run_uuid AND intent.sequence<e.sequence)
         AND NOT EXISTS(SELECT 1 FROM processes other WHERE other.host_id=p.host_id AND other.state!='exited')
         AND NOT EXISTS(SELECT 1 FROM terminal_control_intents pending WHERE pending.terminal_id=s.terminal_id
             AND pending.state IN ('prepared','handshake_resolved','outcome_unknown'))",
        params![c.terminal_id.to_string(),c.process_id.to_string(),c.process_run_uuid.to_string(),
            c.host_id.to_string(),c.action_id.to_string(),c.lease_id.to_string(),
            c.authority_generation.to_string(),c.principal_id.as_str()],|row|row.get(0)
    ).optional().map_err(StoreError::from)
}
