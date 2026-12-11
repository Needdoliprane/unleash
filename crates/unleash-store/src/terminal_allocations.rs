// SPDX-License-Identifier: Apache-2.0
//! Préparation transactionnelle F011 ; aucune identité OS ni opération de host.
//! Le resolver serveur qualifie chemins et environnement. Les fixtures de tests
//! n'attestent ni ce resolver ni un rattachement réel de PTY.

pub mod terminal_acquisition_query;
pub mod terminal_control_history;
mod terminal_expiry;
mod terminal_input_execution;
mod terminal_input_observation;
pub mod terminal_input_types;
pub(crate) mod terminal_input_writer;
pub mod terminal_lifecycle;
pub(crate) mod terminal_release;
pub mod terminal_release_history;
pub(crate) mod terminal_release_observation;
mod terminal_release_recovery;
pub mod terminal_release_types;
pub(crate) mod terminal_renewal;
mod terminal_renewal_observation;
mod terminal_renewal_recovery;
mod terminal_renewal_refusal;
pub mod terminal_renewal_types;

pub use terminal_release_recovery::recover_undispatched_terminal_releases_tx;
pub use terminal_renewal_refusal::TerminalControlRefusalDisposition;

use crate::{CallerAuthority, FenceAssertion, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActionState, ActorId, AuthorityGeneration, DaemonEpoch, DispatchId, Fence, HostId,
    LeaseId, MissionId, PoolId, ProcessId, ProcessRunUuid, ProjectId, ReceiptId, ReservationId,
    Revision, Sha256Digest, TerminalId, TimestampMs,
};

/// Verbe fermé du producteur d'allocation humaine.
pub const TERMINAL_ALLOCATION_VERB: &str = "terminal.acquire";

/// Identity of the explicitly configured user/default host pool; not a grant.
pub const TERMINAL_HOST_POOL_ID: PoolId = PoolId::from_u128(0xf011_1001);
/// Identity of the explicitly configured user/default child pool; not a grant.
pub const TERMINAL_CHILD_POOL_ID: PoolId = PoolId::from_u128(0xf011_1002);
/// Identity of the explicitly configured user/default PTY pool; not a grant.
pub const TERMINAL_PTY_POOL_ID: PoolId = PoolId::from_u128(0xf011_1003);

/// Separate authority transfer; it can never authorize another physical launch.
pub const TERMINAL_CONTROL_VERB: &str = "terminal.acquire_registered";

/// Initial supported control request; shared/observer leases are not inferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalControlMode {
    /// One current controller under a monotone resource fence.
    Exclusive,
}

/// Closed wire payload for an already registered terminal. It contains no OS
/// identity, environment, launch command or caller-supplied authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisteredTerminalControl {
    /// Registered logical terminal, also the command envelope aggregate.
    pub terminal_id: TerminalId,
    /// Physical execution identity already observed by the initial host.
    pub process_run_uuid: ProcessRunUuid,
    /// Exact current project scope revision.
    pub scope_revision: Revision,
    /// Requested control mode; no implicit lease upgrade exists.
    pub control_mode: TerminalControlMode,
}

/// Qualified OS identity backend already recorded by the initial observer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalIdentityBackend {
    /// macOS process information tied to boot/start identity.
    MacosProcPidinfo,
    /// Linux procfs identity tied to boot/start identity.
    LinuxProcfs,
}

/// Store-owned facts read from the existing process record. The public control
/// request cannot supply any of them, and the live host must confirm them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalProcessIdentity {
    /// Previously observed PID, never an adoption request.
    pub pid: u32,
    /// Previously observed process group.
    pub pgid: u32,
    /// Previously observed OS owner.
    pub owner_uid: u32,
    /// Previously observed boot identity.
    pub boot_identity: String,
    /// Previously observed process start identity.
    pub start_identity: String,
    /// Qualified source of those facts.
    pub backend: TerminalIdentityBackend,
}

/// Immutable transfer intent constructed by the writer from authenticated
/// identity and existing OS observations, before the broker is contacted.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalControlContext {
    /// Closed context format.
    pub schema_version: u32,
    /// Exact accepted wire command; reused after an uncertain reply.
    pub command_id: unleash_domain::CommandId,
    /// Durable cause of this transfer action.
    pub receipt_id: ReceiptId,
    /// New control action; distinct from the original process launch action.
    pub action_id: ActionId,
    /// Registered resource.
    pub terminal_id: TerminalId,
    /// Original launch action; never redispatched by this intent.
    pub initial_action_id: ActionId,
    /// Unchanged V010 context acknowledged by the physical host.
    pub initial_context_digest: Sha256Digest,
    /// Existing host, never a newly selected host.
    pub host_id: HostId,
    /// Existing logical process.
    pub process_id: ProcessId,
    /// Existing physical execution.
    pub process_run_uuid: ProcessRunUuid,
    /// Actor resolved from the authenticated connection.
    pub actor_id: ActorId,
    /// Existing human principal resolved by the writer.
    pub principal_id: ActorId,
    /// Current authority lineage, identical to the launch lineage.
    pub authority_generation: AuthorityGeneration,
    /// Current daemon incarnation requesting control.
    pub daemon_epoch: DaemonEpoch,
    /// Current OS boot; another boot does not preserve a PTY.
    pub daemon_boot_identity: String,
    /// Existing project scope.
    pub project_id: ProjectId,
    /// Pinned project scope revision.
    pub scope_revision: Revision,
    /// Existing mission whose owner must still match.
    pub mission_id: MissionId,
    /// Pinned mission revision.
    pub mission_revision: Revision,
    /// Current effective policy revision.
    pub policy_revision: Revision,
    /// Exact security policy snapshot.
    pub security_policy_digest: Sha256Digest,
    /// Exact configured runtime settings read for this transfer.
    pub runtime_settings_digest: Sha256Digest,
    /// Session's former lease, retained historically.
    pub previous_lease_id: LeaseId,
    /// Former controller incarnation.
    pub previous_epoch: DaemonEpoch,
    /// Former resource fence, never reset.
    pub previous_fence: Fence,
    /// Planned successor lease; it is not held before proof activation.
    pub next_lease_id: LeaseId,
    /// Planned higher resource fence.
    pub next_fence: Fence,
    /// Current control CAS observed before this command was accepted.
    pub previous_control_revision: Revision,
    /// Stable deadline derived from configured TTL once, never refreshed by replay.
    pub expires_at_ms: TimestampMs,
    /// Actual identity previously recorded for this exact child, not a requested PID.
    pub expected_os_identity: TerminalProcessIdentity,
    /// Qualified native retirement consumed by this explicit reactivation.
    /// Absent on historical transfers, preserving their canonical encoding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_source: Option<terminal_release_types::TerminalReleasedControlSource>,
    /// Exact expired held lease certified by the writer; never supplied by a client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expired_control: Option<unleash_protocol::ExpiredControlSource>,
}

/// State of a transfer intent. Pending/unknown states never grant a capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalControlState {
    /// Accepted intent, before a transfer effect permit.
    Prepared,
    /// Unique dispatch and transfer permit consumed before host contact.
    HandshakeResolved,
    /// Real host acknowledgement and activation committed atomically.
    Observed,
    /// Host effect/commit may have happened; inspect, never automatically repeat.
    OutcomeUnknown,
    /// Explicit qualified disposition retained historically.
    Disposed,
}
impl TerminalControlState {
    /// Closed `SQLite` spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::HandshakeResolved => "handshake_resolved",
            Self::Observed => "observed",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::Disposed => "disposed",
        }
    }
}

/// Durable internal transfer snapshot, separate from immutable launch context.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalControlRecord {
    /// Exact accepted transfer.
    pub context: TerminalControlContext,
    /// Canonical hash of that context, also the control action payload digest.
    pub context_digest: Sha256Digest,
    /// Lifecycle of this transfer, never a process launch state.
    pub state: TerminalControlState,
    /// Intent CAS, independent of session control revision.
    pub revision: Revision,
    /// Original unique control dispatch if engaged.
    pub dispatch_id: Option<DispatchId>,
    /// Published real host proof, only once verified and committed.
    pub observation_object_hash: Option<Sha256Digest>,
    /// Broker state from the same snapshot; a prepared intent may already have an unknown dispatch.
    pub broker_action_state: Option<ActionState>,
    /// Original broker marker, distinct from the consumed-effect permit above.
    pub broker_dispatch_id: Option<DispatchId>,
}

pub(crate) fn control_read_conn(
    conn: &Connection,
    action: ActionId,
) -> Result<Option<TerminalControlRecord>, StoreError> {
    let row:Option<(String,String,String,i64,Option<String>,Option<String>)>=conn.query_row("SELECT context_json,context_digest,state,revision,dispatch_id,observation_object_hash FROM terminal_control_intents WHERE action_id=?1",[action.to_string()],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?))).optional()?;
    row.map(
        |(encoded, digest, state, revision, dispatch, observation)| {
            let context: TerminalControlContext = serde_json::from_str(&encoded)?;
            let context_digest: Sha256Digest = digest.parse()?;
            if context.action_id != action || canonical_sha256(&context)? != context_digest {
                return Err(invalid("terminal control context digest differs"));
            }
            let state = match state.as_str() {
                "prepared" => TerminalControlState::Prepared,
                "handshake_resolved" => TerminalControlState::HandshakeResolved,
                "observed" => TerminalControlState::Observed,
                "outcome_unknown" => TerminalControlState::OutcomeUnknown,
                "disposed" => TerminalControlState::Disposed,
                _ => return Err(invalid("terminal control state invalid")),
            };
            let broker = crate::broker_writer::inspect_action_conn(conn, action)?;
            Ok(TerminalControlRecord {
                context,
                context_digest,
                state,
                revision: Revision::new(
                    u64::try_from(revision)
                        .map_err(|_| invalid("terminal control revision invalid"))?,
                ),
                dispatch_id: dispatch.map(|id| id.parse()).transpose()?,
                observation_object_hash: observation.map(|hash| hash.parse()).transpose()?,
                broker_action_state: broker.as_ref().map(|snapshot| snapshot.state),
                broker_dispatch_id: broker.and_then(|snapshot| snapshot.dispatch_id),
            })
        },
    )
    .transpose()
}

impl crate::UnleashStore {
    /// Inspect the exact transfer accepted for this actor and command.
    /// # Errors
    /// Refuses malformed durable data; missing/foreign requests remain absent.
    pub fn inspect_terminal_control_request(
        &self,
        actor: &ActorId,
        command: unleash_domain::CommandId,
    ) -> Result<crate::SnapshotProjection<Option<TerminalControlRecord>>, StoreError> {
        self.read_snapshot(|conn,_| {
            let daemon=read_daemon_state_conn(conn)?;
            let high:i64=conn.query_row("SELECT COALESCE(MAX(sequence),0) FROM events WHERE stream_id=?1",[daemon.stream_id.to_string()],|row|row.get(0))?;
            let action:Option<String>=conn.query_row("SELECT action_id FROM terminal_control_intents WHERE actor_id=?1 AND command_id=?2 AND authority_generation=?3",params![actor.as_str(),command.to_string(),daemon.authority_generation.to_string()],|row|row.get(0)).optional()?;
            let value = action.map(|id|control_read_conn(conn,id.parse()?)).transpose()?.flatten();
            Ok(crate::SnapshotProjection {value,cursor:unleash_protocol::EventCursor::new(daemon.stream_id,unleash_domain::Sequence::new(u64::try_from(high).map_err(|_|invalid("terminal watermark invalid"))?))})
        })
    }

    /// Consume one exact durable control dispatch before any host contact.
    /// A returned error, including a lost commit ACK, never grants a retry permit.
    /// # Errors
    /// Refuses another incarnation, stale context, an already consumed marker or expired authority.
    pub fn resolve_terminal_control(
        &self,
        request: ResolveTerminalControlRequest,
    ) -> Result<TerminalControlRecord, StoreError> {
        let config = self.config().clone();
        let result = self.execute_in_writer_tx(crate::WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_conn(tx)?;
            require_security_admin(&request.caller, "AcquireTerminal")?;
            let record = control_read_conn(tx, request.action_id)?
                .ok_or_else(|| invalid("terminal control intention missing"))?;
            let c = &record.context;
            if request.caller.actor_id != c.actor_id
                || request.context_digest != record.context_digest
                || request.authority_generation != c.authority_generation
                || request.expected_revision != record.revision
                || record.state != TerminalControlState::Prepared
                || record.dispatch_id.is_some()
            {
                return Err(invalid("terminal control permit consumed or request differs"));
            }
            if config.clock_uncertain.load(std::sync::atomic::Ordering::Acquire) {
                return Err(invalid("terminal control clock uncertain"));
            }
            let allocation = validate_control_live(tx, &daemon, now, &record)?;
            crate::broker_writer::validate_execution_dispatch_tx(
                tx, &daemon, now, c.action_id, request.dispatch_id,
            )?;
            let resource_key = key(&allocation.context.preparation)?;
            let fence = integer(c.next_fence.as_u64())?;
            if tx.execute("UPDATE resource_fences SET last_fence=?1 WHERE authority_generation=?2 AND resource_kind='terminal' AND resource_key=?3 AND last_fence=?4",params![fence,c.authority_generation.to_string(),resource_key,fence-1])? != 1 {
                return Err(stale("terminal planned fence is no longer available"));
            }
            tx.execute("UPDATE resource_leases SET state='revoked' WHERE lease_id=?1 AND state IN ('held','suspect','reconciling')",[c.previous_lease_id.to_string()])?;
            let active:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM resource_leases WHERE authority_generation=?1 AND resource_kind='terminal' AND resource_key=?2 AND state IN ('held','suspect','reconciling'))",params![c.authority_generation.to_string(),resource_key],|row|row.get(0))?;
            if active { return Err(invalid("terminal has another active controller")); }
            let runtime = control_runtime(tx, now, &allocation)?;
            tx.execute("INSERT INTO resource_leases(lease_id,authority_generation,resource_kind,resource_key,owner_type,owner_id,daemon_epoch,fence,boot_identity,ttl_ms,last_heartbeat_seq,expires_at_ms,state) VALUES(?1,?2,'terminal',?3,'principal',?4,?5,?6,?7,?8,0,?9,'reconciling')",params![c.next_lease_id.to_string(),c.authority_generation.to_string(),resource_key,c.principal_id.as_str(),integer(c.daemon_epoch.as_u64())?,fence,c.daemon_boot_identity,runtime.lease_ttl_ms,c.expires_at_ms.as_i64()])?;
            if tx.execute("UPDATE terminal_control_intents SET state='handshake_resolved',revision=revision+1,dispatch_id=?2 WHERE action_id=?1 AND state='prepared' AND revision=?3 AND dispatch_id IS NULL",params![c.action_id.to_string(),request.dispatch_id.to_string(),integer(record.revision.as_u64())?])? != 1 {
                return Err(invalid("terminal control resolution CAS lost"));
            }
            config.cutpoints.hit(crate::StoreCutpoint::C1BeforeCommandCommit)?;
            control_read_conn(tx,c.action_id)?.ok_or_else(||invalid("terminal control disappeared"))
        })?;
        self.config()
            .cutpoints
            .hit(crate::StoreCutpoint::C2AfterCommandCommit)?;
        Ok(result)
    }
}

/// Internal one-use request produced only after the broker's dispatch ACK.
#[derive(Debug, Clone)]
pub struct ResolveTerminalControlRequest {
    /// Exact control action, never the initial launch action.
    pub action_id: ActionId,
    /// Unique durable marker for this action.
    pub dispatch_id: DispatchId,
    /// Current lineage.
    pub authority_generation: AuthorityGeneration,
    /// Exact pending-intention CAS.
    pub expected_revision: Revision,
    /// Accepted immutable context.
    pub context_digest: Sha256Digest,
    /// Authenticated internal caller.
    pub caller: CallerAuthority,
}

/// Non-secret, correlated facts from the already running host after transfer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalControlObservation {
    /// Exact transfer action.
    pub action_id: ActionId,
    /// Unique durable transfer marker.
    pub dispatch_id: DispatchId,
    /// Immutable accepted transfer.
    pub context_digest: Sha256Digest,
    /// Existing terminal, never a fresh PTY.
    pub terminal_id: TerminalId,
    /// Existing host.
    pub host_id: HostId,
    /// Existing physical execution.
    pub process_run_uuid: ProcessRunUuid,
    /// Same verified OS identity as the original launch.
    pub os_identity: TerminalProcessIdentity,
    /// Exact acknowledged new daemon incarnation.
    pub daemon_epoch: DaemonEpoch,
    /// Exact acknowledged higher resource fence.
    pub resource_fence: Fence,
    /// Hash of the actual non-secret correlated ACK.
    pub transfer_ack_digest: Sha256Digest,
    /// Hash of the actual protected manifest read after the ACK.
    pub manifest_digest: Sha256Digest,
    /// Host-attested effective environment, unchanged by transfer.
    pub effective_environment_digest: Sha256Digest,
    /// Durable output offset at the observation.
    pub durable_log_seq: u64,
    /// Largest confirmed native input sequence.
    pub last_confirmed_input_seq: u64,
    /// Ambiguous native writes retained across transfer; never replayed.
    pub unknown_input_seqs: Vec<u64>,
    /// Capture time before proof publication and the broker receipt.
    pub observed_at_ms: TimestampMs,
}

impl crate::UnleashStore {
    /// Activate the new controller only with a published host proof and its exact broker observation.
    /// # Errors
    /// Refuses mismatched identities, stale incarnation/CAS, absent proof, or noncausal timestamps.
    pub fn commit_terminal_control_observation(
        &self,
        observation: TerminalControlObservation,
        phase: crate::BrokerPhaseRequest,
    ) -> Result<crate::BrokerPhaseCommit, StoreError> {
        let config = self.config().clone();
        let committed = self.execute_in_writer_tx(crate::WriteCriticality::Normal,move|tx,now| {
            let d=read_daemon_state_conn(tx)?;
            let record=control_read_conn(tx,observation.action_id)?.ok_or_else(||invalid("terminal control observation has no intention"))?;
            let c=&record.context;
            let digest=canonical_sha256(&observation)?;
            let crate::BrokerPhase::Observation {action_id,receipt,..}=&phase.phase else {return Err(invalid("terminal control requires observation phase"));};
            if *action_id!=c.action_id || receipt.dispatch_id!=observation.dispatch_id
                || record.dispatch_id!=Some(observation.dispatch_id)
                || receipt.state!=ActionState::ObservedSuccess || receipt.output_digest!=Some(digest)
                || observation.context_digest!=record.context_digest
                || observation.terminal_id!=c.terminal_id || observation.host_id!=c.host_id
                || observation.process_run_uuid!=c.process_run_uuid
                || observation.os_identity!=c.expected_os_identity
                || observation.daemon_epoch!=c.daemon_epoch || observation.resource_fence!=c.next_fence
                || observation.unknown_input_seqs.len()>65536
                || observation.unknown_input_seqs.contains(&0)
            {return Err(invalid("terminal control observation differs from accepted transfer"));}
            if record.state==TerminalControlState::Observed {
                if record.observation_object_hash!=Some(digest) {return Err(invalid("terminal control proof replay differs"));}
                return crate::broker_writer::commit_phase_tx(tx,&config,now,&phase);
            }
            if !matches!(record.state,TerminalControlState::HandshakeResolved|TerminalControlState::OutcomeUnknown) {
                return Err(invalid("terminal control has no consumed effect permit"));
            }
            let allocation=validate_control_live(tx,&d,now,&record)?;
            let next=control_lease(tx,c.next_lease_id)?;
            if next.resource_kind!="terminal" || next.resource_key!=key(&allocation.context.preparation)? {
                return Err(invalid("terminal successor lease resource differs"));
            }
            crate::broker_writer::validate_execution_dispatch_tx(tx,&d,now,c.action_id,observation.dispatch_id)?;
            let started:i64=tx.query_row("SELECT started_at_ms FROM action_dispatches WHERE dispatch_id=?1 AND action_id=?2",params![observation.dispatch_id.to_string(),c.action_id.to_string()],|row|row.get(0))?;
            if observation.observed_at_ms.as_i64()<started || observation.observed_at_ms>receipt.observed_at_ms {
                return Err(invalid("terminal control capture timestamp is outside dispatch and receipt"));
            }
            let evidence:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM object_references f JOIN object_records o ON o.object_hash=f.object_hash WHERE f.owner_kind='terminal_control_observation' AND f.owner_id=?1 AND f.source_field=?2 AND f.object_hash=?3 AND f.state='live' AND o.state='live')",params![c.action_id.to_string(),observation.dispatch_id.to_string(),digest.to_string()],|row|row.get(0))?;
            if !evidence {return Err(invalid("terminal control observation object is not published"));}
            terminal_release::validate_reactivation_ack(tx,&config,&record,&observation)?;
            terminal_expiry::validate_ack(tx,&config,&record,&observation)?;
            if tx.execute("UPDATE resource_leases SET state='held' WHERE lease_id=?1 AND state='reconciling' AND authority_generation=?2 AND daemon_epoch=?3 AND fence=?4 AND boot_identity=?5 AND owner_type='principal' AND owner_id=?6 AND expires_at_ms=?7",params![c.next_lease_id.to_string(),c.authority_generation.to_string(),integer(c.daemon_epoch.as_u64())?,integer(c.next_fence.as_u64())?,c.daemon_boot_identity,c.principal_id.as_str(),c.expires_at_ms.as_i64()])?!=1 {return Err(stale("terminal successor lease differs"));}
            if tx.execute("UPDATE terminal_sessions SET lease_id=?2,control_revision=control_revision+1,durable_log_seq=MAX(durable_log_seq,?3),state='ready' WHERE terminal_id=?1 AND process_id=?4 AND lease_id=?5 AND control_revision=?6",params![c.terminal_id.to_string(),c.next_lease_id.to_string(),integer(observation.durable_log_seq)?,c.process_id.to_string(),c.previous_lease_id.to_string(),integer(c.previous_control_revision.as_u64())?])?!=1 {return Err(invalid("terminal activation CAS lost"));}
            tx.execute("UPDATE processes SET state='live',last_observed_at_ms=?2 WHERE process_id=?1 AND process_run_uuid=?3",params![c.process_id.to_string(),observation.observed_at_ms.as_i64(),c.process_run_uuid.to_string()])?;
            for id in [allocation.context.host_reservation_id,allocation.context.child_reservation_id,allocation.context.pty_reservation_id] {
                if tx.execute("UPDATE capacity_reservations SET state='held',daemon_epoch=?2 WHERE reservation_id=?1 AND state IN ('held','reconciling') AND authority_generation=?3",params![id.to_string(),integer(c.daemon_epoch.as_u64())?,c.authority_generation.to_string()])?!=1 {return Err(invalid("terminal retained hold disappeared"));}
            }
            if tx.execute("UPDATE terminal_control_intents SET state='observed',revision=revision+1,observation_object_hash=?2 WHERE action_id=?1 AND state IN ('handshake_resolved','outcome_unknown') AND revision=?3 AND dispatch_id=?4",params![c.action_id.to_string(),digest.to_string(),integer(record.revision.as_u64())?,observation.dispatch_id.to_string()])?!=1 {return Err(invalid("terminal observation CAS lost"));}
            terminal_renewal_recovery::dispose_linked_transfer_tx(tx,&record,&observation)?;
            let proof=TerminalObservationProof {phase_digest:canonical_sha256(&phase.phase)?,resize_result:None};
            crate::broker_writer::commit_terminal_observation_tx(tx,&config,now,&phase,&proof)
        })?;
        if !committed.replayed {
            self.config()
                .cutpoints
                .hit(crate::StoreCutpoint::C2AfterCommandCommit)?;
        }
        Ok(committed)
    }

    /// Retire atomiquement une allocation de terminal jamais dispatchée (`state = 'allocated'`,
    /// `dispatch_id IS NULL`) avec preuve CAS causale (`terminal_disposition_observations` +
    /// `evidence`), libère le bail et les trois réservations de capacité auxiliaires.
    ///
    /// Si `cancel_if_active` est vrai, bascule également une action encore non terminale
    /// (`prepared`, `authorizing`, `approval_required`, `authorized`) vers `cancelled`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la préparation CAS ou la transaction atomique échoue.
    pub fn dispose_undispatched_terminal_allocation_by_action(
        &self,
        action_id: ActionId,
        cancel_if_active: bool,
        reason: &str,
    ) -> Result<Option<TerminalId>, StoreError> {
        dispose_undispatched_terminal_allocation_inner(
            self,
            action_id,
            cancel_if_active,
            reason,
            false,
        )
    }

    /// Vérifie si une allocation de terminal associée à `action_id` a dépassé l'échéance de son
    /// bail ; le cas échéant, annule l'action et libère atomiquement l'allocation, son bail et
    /// ses trois réservations de capacité, puis retourne `Some(terminal_id)`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture, la préparation CAS ou la transaction échoue.
    pub fn expire_terminal_approval_if_lease_expired(
        &self,
        action_id: ActionId,
    ) -> Result<Option<TerminalId>, StoreError> {
        dispose_undispatched_terminal_allocation_inner(
            self,
            action_id,
            true,
            "lease_expired_before_approval",
            true,
        )
    }

    /// Prépare de façon non-mutante (CAS + pin `held` uniquement) la preuve de disposition
    /// d'une allocation de terminal jamais dispatchée avant l'exécution atomique de
    /// `ResolveActionApproval(Deny)`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture ou l'écriture CAS préparatoire échoue.
    pub fn prepare_undispatched_terminal_disposition_for_denial(
        &self,
        action_id: ActionId,
    ) -> Result<Option<crate::PreparedObjectHandle>, StoreError> {
        prepare_undispatched_disposition_proof(self, action_id, "human_approval_denied", false)
    }

    /// Libère un pin de préparation CAS resté inutilisé après échec ou rejeu de
    /// `ResolveActionApproval(Deny)`.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la transaction `SQLite` échoue.
    pub fn release_unused_disposition_pin(
        &self,
        prepared: crate::PreparedObjectHandle,
    ) -> Result<(), StoreError> {
        self.execute_in_writer_tx(crate::WriteCriticality::Normal, move |tx, now| {
            tx.execute(
                "UPDATE object_pins SET state = 'released', released_at_ms = ?2
                 WHERE pin_id = ?1 AND state IN ('held', 'reconciling')",
                params![prepared.pin_id, now.as_i64()],
            )?;
            Ok(())
        })
    }

    /// Refuses and unblocks a prepared undispatched `terminal_renewal_intents` row when its session
    /// lease expired before human approval (`StaleEpoch`), cancelling the awaiting action.
    ///
    /// # Errors
    /// Retourne [`StoreError`] si la lecture ou la transition transactionnelle échoue.
    pub fn expire_terminal_renewal_if_lease_expired(
        &self,
        action_id: ActionId,
    ) -> Result<Option<unleash_protocol::EventCursor>, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(crate::WriteCriticality::Normal, move |tx, now| {
            let d = read_daemon_state_conn(tx)?;
            let Some(record) = terminal_renewal::read_renewal_conn(tx, action_id)? else {
                return Ok(None);
            };
            let c = &record.context;
            if !is_prepared_undispatched_renewal_for_incarnation(tx, &d, &record)? {
                return Ok(None);
            }
            let lease_row: Option<(i64, String)> = tx
                .query_row(
                    "SELECT l.expires_at_ms, l.state
                     FROM terminal_sessions s
                     JOIN resource_leases l ON l.lease_id = s.lease_id
                     WHERE s.terminal_id = ?1",
                    [c.terminal_id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if lease_row
                .as_ref()
                .is_some_and(|(exp, st)| st == "held" && *exp > now.as_i64())
            {
                return Ok(None);
            }
            if matches!(
                record.broker_action_state,
                Some(
                    ActionState::Prepared
                        | ActionState::Authorizing
                        | ActionState::ApprovalRequired
                        | ActionState::Authorized
                )
            ) {
                let changed = tx.execute(
                    "UPDATE actions SET state='cancelled',authorization_ref=NULL,revision=revision+1,updated_at_ms=?2
                     WHERE action_id=?1 AND state IN ('prepared','authorizing','approval_required','authorized')
                       AND authority_generation=?3 AND daemon_epoch=?4 AND control_principal_id=?5
                       AND EXISTS(SELECT 1 FROM broker_intents i WHERE i.action_id=actions.action_id
                                  AND json_extract(i.intent_json,'$.payload_digest')=?6)",
                    params![
                        c.action_id.to_string(),
                        now.as_i64(),
                        c.authority_generation.to_string(),
                        integer(c.daemon_epoch.as_u64())?,
                        c.principal_id.as_str(),
                        record.context_digest.to_string(),
                    ],
                )?;
                if changed != 1 {
                    return Err(invalid(
                        "terminal renewal lease expiry differs from its broker intention",
                    ));
                }
            }
            let cursor = refuse_prepared_renewal_tx(
                tx,
                &*config.id_generator,
                &d,
                now,
                &record,
                &config.consumer_version,
            )?;
            Ok(Some(cursor))
        })
    }
}

fn is_prepared_undispatched_renewal_for_incarnation(
    tx: &Transaction<'_>,
    d: &DaemonStateRow,
    record: &terminal_renewal_types::TerminalRenewalRecord,
) -> Result<bool, StoreError> {
    let c = &record.context;
    if c.authority_generation != d.authority_generation
        || c.daemon_epoch != d.daemon_epoch
        || c.daemon_boot_identity != d.boot_identity
        || record.state != terminal_renewal_types::TerminalRenewalState::Prepared
        || record.dispatch_id.is_some()
        || record.broker_dispatch_id.is_some()
    {
        return Ok(false);
    }
    Ok(tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id=?1)
         AND NOT EXISTS(SELECT 1 FROM broker_dispatches WHERE action_id=?1)
         AND NOT EXISTS(SELECT 1 FROM broker_phase_records WHERE action_id=?1
             AND (phase_key='dispatch' OR phase_key LIKE 'observation:%'))
         AND NOT EXISTS(SELECT 1 FROM actions a WHERE a.action_id=?1 AND
            (a.state NOT IN ('prepared','authorizing','approval_required','authorized','denied','cancelled')
             OR a.control_principal_id IS NOT ?2 OR a.authority_generation!=?3 OR a.daemon_epoch!=?4
             OR NOT EXISTS(SELECT 1 FROM broker_intents i WHERE i.action_id=a.action_id
                           AND json_extract(i.intent_json,'$.payload_digest')=?5)))",
        params![
            c.action_id.to_string(),
            c.principal_id.as_str(),
            c.authority_generation.to_string(),
            integer(c.daemon_epoch.as_u64())?,
            record.context_digest.to_string(),
        ],
        |row| row.get(0),
    )?)
}

fn refuse_prepared_renewal_tx(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    d: &DaemonStateRow,
    now: TimestampMs,
    record: &terminal_renewal_types::TerminalRenewalRecord,
    consumer_version: &str,
) -> Result<unleash_protocol::EventCursor, StoreError> {
    let c = &record.context;
    let payload = json!({
        "action_id": c.action_id,
        "command_id": c.command_id,
        "receipt_id": c.receipt_id,
        "terminal_id": c.terminal_id,
        "context_digest": record.context_digest,
        "reason": terminal_renewal_refusal::RefusalReason::AuthorizationDenied,
        "operation": if c.resize.is_some() { "resize" } else { "renewal" }
    });
    let payload_hash = canonical_sha256(&payload)?;
    let event_id = id_gen.new_uuid().to_string();
    let next_revision = integer(
        record
            .revision
            .as_u64()
            .checked_add(1)
            .ok_or_else(|| invalid("terminal intention revision overflow"))?,
    )?;
    tx.execute(
        "INSERT INTO events
         (event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
          event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
          recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity, causation_kind,
          causation_id, causation_receipt_id, correlation_id)
         VALUES (?1, ?2, 'terminal_control_intent', ?3, ?11, 0,
                 'TerminalControlDispatchRefused', 1, ?4, ?5, ?5, ?6, ?6,
                 ?7, 'full', ?8, 'restricted', 'command', ?9, ?9, ?10)",
        params![
            event_id,
            d.stream_id.to_string(),
            c.action_id.to_string(),
            c.project_id.to_string(),
            c.actor_id.as_str(),
            now.as_i64(),
            serde_json::to_string(&payload)?,
            payload_hash.to_string(),
            c.receipt_id.to_string(),
            c.terminal_id.to_string(),
            next_revision,
        ],
    )?;
    let sequence = u64::try_from(tx.last_insert_rowid())
        .map_err(|_| invalid("terminal refusal event sequence invalid"))?;
    tx.execute(
        "INSERT INTO outbox
         (event_id, destination, state, delivery_attempt, next_attempt_at_ms,
          authority_generation, consumer_version, delivery_key, rearm_count)
         VALUES (?1, 'clients', 'pending', 0, ?2, ?3, ?4, ?5, 0)",
        params![
            event_id,
            now.as_i64(),
            d.authority_generation.to_string(),
            consumer_version,
            format!("{event_id}:clients"),
        ],
    )?;
    let changed = tx.execute(
        "UPDATE terminal_renewal_intents SET refusal_event_id=?2,revision=revision+1
         WHERE action_id=?1 AND state='prepared' AND revision=?3
           AND refusal_event_id IS NULL AND dispatch_id IS NULL",
        params![
            c.action_id.to_string(),
            event_id,
            integer(record.revision.as_u64())?
        ],
    )?;
    if changed != 1 {
        return Err(invalid("terminal refusal lost its pending intention"));
    }
    Ok(unleash_protocol::EventCursor::new(
        d.stream_id,
        unleash_domain::Sequence::new(sequence),
    ))
}

const DISPOSITION_PRODUCER_ID: &str = "system:terminal-disposition";

fn undispatched_disposition_proof_bytes(
    record: &TerminalAllocationRecord,
    reason: &str,
) -> Result<(Vec<u8>, Sha256Digest), StoreError> {
    let proof = json!({
        "schema_version": 1,
        "kind": "undispatched_terminal_disposition",
        "terminal_id": record.context.terminal_id,
        "action_id": record.context.action_id,
        "context_digest": record.context_digest,
        "reason": reason,
    });
    let proof_bytes = unleash_protocol::canonicalize_to_vec(&proof)?;
    let proof_hash = Sha256Digest::from_bytes(&proof_bytes);
    Ok((proof_bytes, proof_hash))
}

fn dispose_undispatched_terminal_allocation_inner(
    store: &crate::UnleashStore,
    action_id: ActionId,
    cancel_if_active: bool,
    reason: &str,
    require_lease_expired: bool,
) -> Result<Option<TerminalId>, StoreError> {
    let Some(prepared) =
        prepare_undispatched_disposition_proof(store, action_id, reason, require_lease_expired)?
    else {
        return Ok(None);
    };
    let cfg = store.config().clone();
    let reason_owned = reason.to_owned();
    store.execute_in_writer_tx(crate::WriteCriticality::Normal, move |tx, now| {
        tx_retire_undispatched_allocation(
            tx,
            &*cfg.id_generator,
            now,
            action_id,
            &prepared,
            cancel_if_active,
            &reason_owned,
            require_lease_expired,
        )
    })
}

fn prepare_undispatched_disposition_proof(
    store: &crate::UnleashStore,
    action_id: ActionId,
    reason: &str,
    require_lease_expired: bool,
) -> Result<Option<crate::PreparedObjectHandle>, StoreError> {
    let now_check = store.config().clock.now_ms();
    let pre = store.read_snapshot(move |conn, _| {
        let Some(rec) = for_action(conn, action_id)? else {
            return Ok(None);
        };
        if rec.state != TerminalAllocationState::Allocated || rec.dispatch_id.is_some() {
            return Ok(None);
        }
        let lease_row: Option<(i64, String)> = conn
            .query_row(
                "SELECT expires_at_ms, state FROM resource_leases WHERE lease_id = ?1",
                [rec.context.lease_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(Some((rec, lease_row)))
    })?;
    let Some((record, lease_row)) = pre else {
        return Ok(None);
    };
    if require_lease_expired {
        let expired = lease_row.is_none_or(|(exp, st)| exp <= now_check.as_i64() || st != "held")
            || record.context.lease_expires_at <= now_check;
        if !expired {
            return Ok(None);
        }
    }

    let (proof_bytes, proof_hash) = undispatched_disposition_proof_bytes(&record, reason)?;
    let prepared = store.prepare_object(crate::PrepareObjectRequest {
        object_hash: proof_hash,
        byte_length: u64::try_from(proof_bytes.len()).unwrap_or(u64::MAX),
        media_type: "application/json".into(),
        owner_kind: "terminal_disposition_observation".into(),
        owner_id: record.context.terminal_id.to_string(),
    })?;
    store.write_prepared_object_bytes(&prepared, &proof_bytes)?;
    Ok(Some(prepared))
}

/// Retires an undispatched `terminal_allocations` row and releases its lease + 3 capacity holds
/// in the exact same `SQLite` transaction as `ResolveActionApproval(Deny)` (`A04-106`).
pub(crate) fn tx_retire_undispatched_allocation_on_denial(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    now: TimestampMs,
    action_id: ActionId,
    reason: &str,
) -> Result<(), StoreError> {
    let Some(r) = for_action(tx, action_id)? else {
        return Ok(());
    };
    if r.state != TerminalAllocationState::Allocated || r.dispatch_id.is_some() {
        return Ok(());
    }
    let has_dispatch: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id = ?1)
             OR EXISTS(SELECT 1 FROM broker_dispatches WHERE action_id = ?1)",
        [action_id.to_string()],
        |row| row.get(0),
    )?;
    if has_dispatch {
        return Ok(());
    }

    let c = &r.context;
    let (_, proof_hash) = undispatched_disposition_proof_bytes(&r, reason)?;
    let prepared_pin: Option<(String, i64, String)> = tx
        .query_row(
            "SELECT p.pin_id, p.object_generation, o.relative_path
             FROM object_pins p
             JOIN object_records o ON o.object_hash = p.object_hash AND o.object_generation = p.object_generation
             WHERE p.object_hash = ?1
               AND p.pin_kind = 'preparation'
               AND p.owner_kind = 'terminal_disposition_observation'
               AND p.owner_id = ?2
               AND p.state IN ('held', 'reconciling')
               AND o.state IN ('prepared', 'live')
             ORDER BY p.rowid DESC LIMIT 1",
            params![proof_hash.as_prefixed_str(), c.terminal_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((pin_id, object_generation, relative_path)) = prepared_pin {
        let prepared = crate::PreparedObjectHandle {
            object_hash: proof_hash,
            object_generation,
            relative_path,
            pin_id,
            already_live: false,
            is_physical_writer: false,
        };
        record_undispatched_disposition_evidence_tx(tx, id_gen, now, &r, &prepared, false, reason)?;
    }

    let lease_st: Option<String> = tx
        .query_row(
            "SELECT state FROM resource_leases WHERE lease_id = ?1",
            [c.lease_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(ref st) = lease_st
        && matches!(st.as_str(), "held" | "suspect" | "reconciling")
    {
        crate::leases::tx_release_lease(tx, c.lease_id)?;
    }
    release_held_terminal_reservations(tx, now, c)?;
    Ok(())
}

/// Refuses a pending undispatched `terminal_renewal_intents` row inside the exact same `SQLite`
/// transaction as `ResolveActionApproval(Deny)` so the terminal cannot remain wedged.
pub(crate) fn tx_refuse_terminal_renewal_on_denial(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    now: TimestampMs,
    action_id: ActionId,
) -> Result<(), StoreError> {
    let d = read_daemon_state_conn(tx)?;
    let Some(record) = terminal_renewal::read_renewal_conn(tx, action_id)? else {
        return Ok(());
    };
    if record.broker_action_state != Some(ActionState::Denied)
        || !is_prepared_undispatched_renewal_for_incarnation(tx, &d, &record)?
    {
        return Ok(());
    }
    let consumer_version: String = tx
        .query_row(
            "SELECT consumer_version FROM outbox
             WHERE consumer_version IS NOT NULL
             ORDER BY rowid DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| "0.1.0".to_owned());
    let _ = refuse_prepared_renewal_tx(tx, id_gen, &d, now, &record, &consumer_version)?;
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Transaction atomique fermée de retrait d'une allocation de terminal jamais dispatchée"
)]
fn tx_retire_undispatched_allocation(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    now: TimestampMs,
    action_id: ActionId,
    prepared: &crate::PreparedObjectHandle,
    cancel_if_active: bool,
    reason: &str,
    require_lease_expired: bool,
) -> Result<Option<TerminalId>, StoreError> {
    let release_unused_pin = |tx: &Transaction<'_>| -> Result<(), StoreError> {
        tx.execute(
            "UPDATE object_pins SET state = 'released', released_at_ms = ?2
             WHERE pin_id = ?1 AND state IN ('held', 'reconciling')",
            params![prepared.pin_id, now.as_i64()],
        )?;
        Ok(())
    };
    let Some(r) = for_action(tx, action_id)? else {
        release_unused_pin(tx)?;
        return Ok(None);
    };
    if r.state != TerminalAllocationState::Allocated || r.dispatch_id.is_some() {
        release_unused_pin(tx)?;
        return Ok(None);
    }
    let has_dispatch: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id = ?1)
             OR EXISTS(SELECT 1 FROM broker_dispatches WHERE action_id = ?1)",
        [action_id.to_string()],
        |row| row.get(0),
    )?;
    if has_dispatch {
        release_unused_pin(tx)?;
        return Ok(None);
    }

    let c = &r.context;
    let lease_state_and_exp: Option<(i64, String)> = tx
        .query_row(
            "SELECT expires_at_ms, state FROM resource_leases WHERE lease_id = ?1",
            [c.lease_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if require_lease_expired
        && lease_state_and_exp
            .as_ref()
            .is_some_and(|(exp, st)| st == "held" && *exp > now.as_i64())
        && c.lease_expires_at > now
    {
        release_unused_pin(tx)?;
        return Ok(None);
    }

    record_undispatched_disposition_evidence_tx(
        tx,
        id_gen,
        now,
        &r,
        prepared,
        cancel_if_active,
        reason,
    )?;

    if let Some((_, ref lease_st)) = lease_state_and_exp
        && matches!(lease_st.as_str(), "held" | "suspect" | "reconciling")
    {
        crate::leases::tx_release_lease(tx, c.lease_id)?;
    }
    release_held_terminal_reservations(tx, now, c)?;
    Ok(Some(c.terminal_id))
}

fn record_undispatched_disposition_evidence_tx(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    now: TimestampMs,
    r: &TerminalAllocationRecord,
    prepared: &crate::PreparedObjectHandle,
    cancel_if_active: bool,
    reason: &str,
) -> Result<(), StoreError> {
    let c = &r.context;
    tx.execute(
        "INSERT INTO principals (principal_id, principal_kind, actor_id, state, created_at_ms)
         VALUES (?1, 'system', ?1, 'active', ?2)
         ON CONFLICT(principal_id) DO UPDATE SET
           principal_kind = 'system',
           state = 'active'",
        params![DISPOSITION_PRODUCER_ID, now.as_i64()],
    )?;
    crate::objects::tx_publish_object_reference(
        tx,
        id_gen,
        now,
        &crate::PublishObjectReferenceRequest {
            pin_id: prepared.pin_id.clone(),
            object_hash: prepared.object_hash,
            object_generation: prepared.object_generation,
            owner_kind: "terminal_disposition_observation".into(),
            owner_id: c.terminal_id.to_string(),
            source_field: format!("undispatched:{reason}"),
        },
    )?;

    if cancel_if_active {
        tx.execute(
            "UPDATE actions
             SET state = 'cancelled', authorization_ref = NULL, revision = revision + 1,
                 updated_at_ms = ?2
             WHERE action_id = ?1
               AND state IN ('prepared', 'authorizing', 'approval_required', 'authorized')",
            params![c.action_id.to_string(), now.as_i64()],
        )?;
    }

    let evidence_id = id_gen.new_uuid().to_string();
    tx.execute(
        "INSERT INTO terminal_disposition_observations
         (evidence_id, terminal_id, context_digest, observation_object_hash, dispatch_id)
         VALUES (?1, ?2, ?3, ?4, NULL)",
        params![
            evidence_id,
            c.terminal_id.to_string(),
            r.context_digest.to_string(),
            prepared.object_hash.to_string(),
        ],
    )?;
    tx.execute(
        "INSERT INTO evidence
         (evidence_id, kind, action_id, snapshot_ref, object_hash, producer_id,
          observed_at_ms, schema_version, availability)
         VALUES (?1, 'observation', ?2, ?3, ?4, ?5, ?6, 1, 'available')",
        params![
            evidence_id,
            c.action_id.to_string(),
            format!("terminal-disposition:v1:{}", r.context_digest),
            prepared.object_hash.to_string(),
            DISPOSITION_PRODUCER_ID,
            now.as_i64(),
        ],
    )?;
    let updated = tx.execute(
        "UPDATE terminal_allocations
         SET state = 'retired', revision = revision + 1,
             retirement_evidence_id = ?2, retired_at_ms = ?3
         WHERE terminal_id = ?1 AND state = 'allocated' AND revision = ?4",
        params![
            c.terminal_id.to_string(),
            evidence_id,
            now.as_i64(),
            integer(r.revision.as_u64())?,
        ],
    )?;
    if updated != 1 {
        return Err(invalid(
            "terminal allocation modified concurrently during retirement",
        ));
    }
    Ok(())
}

fn release_held_terminal_reservations(
    tx: &Transaction<'_>,
    now: TimestampMs,
    c: &TerminalAllocationContext,
) -> Result<(), StoreError> {
    for res_id in [
        c.host_reservation_id,
        c.child_reservation_id,
        c.pty_reservation_id,
    ] {
        let res_st: Option<String> = tx
            .query_row(
                "SELECT state FROM capacity_reservations WHERE reservation_id = ?1",
                [res_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if matches!(res_st.as_deref(), Some("held" | "reconciling")) {
            crate::budgets::tx_release_capacity_reservation_verified(tx, now, res_id)?;
        }
    }
    Ok(())
}

fn validate_control_live(
    tx: &Transaction<'_>,
    d: &DaemonStateRow,
    now: TimestampMs,
    record: &TerminalControlRecord,
) -> Result<TerminalAllocationRecord, StoreError> {
    let c = &record.context;
    terminal_release::validate_reactivation_source(tx, c)?;
    terminal_expiry::validate_source(tx, d, now, record)?;
    validate_incarnation(tx, d, c.action_id)?;
    if d.mode != unleash_domain::DaemonMode::Ready
        || c.expires_at_ms <= now
        || principal(tx, &c.actor_id)? != c.principal_id
    {
        return Err(invalid("terminal control authority expired or unavailable"));
    }
    let allocation =
        read_conn(tx, c.terminal_id)?.ok_or_else(|| invalid("terminal launch missing"))?;
    if allocation.context_digest != c.initial_context_digest
        || allocation.context.action_id != c.initial_action_id
        || allocation.context.host_id != c.host_id
        || allocation.context.process_id != c.process_id
        || allocation.context.process_run_uuid != c.process_run_uuid
        || allocation.context.authority_generation != c.authority_generation
        || allocation.context.actor_id != c.actor_id
        || allocation.context.principal_id != c.principal_id
        || control_identity(tx, d, &allocation)? != c.expected_os_identity
    {
        return Err(invalid("terminal control initial registration differs"));
    }
    let runtime = control_runtime(tx, now, &allocation)?;
    if canonical_sha256(&runtime)? != c.runtime_settings_digest
        || policy(tx, c.project_id)? != (c.policy_revision, c.security_policy_digest)
    {
        return Err(invalid("terminal control settings or policy changed"));
    }
    let mut scoped = allocation.context.preparation.clone();
    scoped.scope = TerminalAllocationScope::ProjectConfiguration {
        project_id: c.project_id,
        revision: c.scope_revision,
    };
    scoped.mission_revision = c.mission_revision;
    scoped.lease_ttl_ms = runtime.lease_ttl_ms;
    validate_preparation(tx, now, &scoped, &c.actor_id, &c.principal_id)?;
    control_holds(tx, d, &allocation)?;
    let session:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM terminal_sessions WHERE terminal_id=?1 AND process_id=?2 AND lease_id=?3 AND control_revision=?4)",params![c.terminal_id.to_string(),c.process_id.to_string(),c.previous_lease_id.to_string(),integer(c.previous_control_revision.as_u64())?],|row|row.get(0))?;
    let receipt:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM command_receipts WHERE receipt_id=?1 AND actor_id=?2 AND command_id=?3 AND aggregate_id=?4 AND command_type='AcquireTerminal' AND authority_generation=?5 AND state='accepted' AND response_state='full')",params![c.receipt_id.to_string(),c.actor_id.as_str(),c.command_id.to_string(),c.terminal_id.to_string(),c.authority_generation.to_string()],|row|row.get(0))?;
    let previous = control_lease(tx, c.previous_lease_id)?;
    if !session
        || !receipt
        || previous.authority_generation != c.authority_generation
        || previous.boot_identity != c.daemon_boot_identity
        || previous.resource_kind != "terminal"
        || previous.resource_key != key(&allocation.context.preparation)?
        || previous.owner_type != "principal"
        || previous.owner_id != c.principal_id.as_str()
        || previous.daemon_epoch != c.previous_epoch
        || previous.fence != c.previous_fence
    {
        return Err(invalid(
            "terminal control receipt, session or former lease differs",
        ));
    }
    Ok(allocation)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlLease {
    lease_id: LeaseId,
    authority_generation: AuthorityGeneration,
    daemon_epoch: DaemonEpoch,
    fence: Fence,
    resource_kind: String,
    resource_key: String,
    owner_type: String,
    owner_id: String,
    boot_identity: String,
    state: String,
    expires_at_ms: TimestampMs,
}
fn control_lease(conn: &Connection, id: LeaseId) -> Result<ControlLease, StoreError> {
    let encoded:String=conn.query_row("SELECT json_object('lease_id',lease_id,'authority_generation',authority_generation,'daemon_epoch',daemon_epoch,'fence',fence,'resource_kind',resource_kind,'resource_key',resource_key,'owner_type',owner_type,'owner_id',owner_id,'boot_identity',boot_identity,'state',state,'expires_at_ms',expires_at_ms) FROM resource_leases WHERE lease_id=?1",[id.to_string()],|row|row.get(0))?;
    Ok(serde_json::from_str(&encoded)?)
}
fn control_identity(
    conn: &Connection,
    d: &DaemonStateRow,
    allocation: &TerminalAllocationRecord,
) -> Result<TerminalProcessIdentity, StoreError> {
    let c = &allocation.context;
    if allocation.state != TerminalAllocationState::LaunchResolved
        || allocation.action_state != Some(ActionState::ObservedSuccess)
    {
        return Err(invalid("terminal has no confirmed registered launch"));
    }
    let encoded:Option<String>=conn.query_row("SELECT json_object('pid',p.pid,'pgid',p.pgid,'owner_uid',p.owner_uid,'boot_identity',p.boot_identity,'start_identity',p.start_identity,'backend',p.identity_backend) FROM terminal_sessions s JOIN processes p ON p.process_id=s.process_id WHERE s.terminal_id=?1 AND p.process_id=?2 AND p.action_id=?3 AND p.process_run_uuid=?4 AND p.host_id=?5 AND p.authority_generation=?6 AND p.cwd_ref=?7 AND s.mission_id=?8 AND s.purpose_key=?9 AND s.owner_agent_id IS NULL AND p.state IN ('live','suspect') AND s.state IN ('ready','busy','detached','suspect')",params![c.terminal_id.to_string(),c.process_id.to_string(),c.action_id.to_string(),c.process_run_uuid.to_string(),c.host_id.to_string(),c.authority_generation.to_string(),c.preparation.process_spec.cwd_canonical,c.preparation.mission_id.to_string(),c.preparation.purpose_key],|row|row.get(0)).optional()?;
    let identity: TerminalProcessIdentity = serde_json::from_str(
        &encoded.ok_or_else(|| invalid("terminal process registration is not controllable"))?,
    )?;
    if identity.pid == 0
        || identity.pgid == 0
        || identity.owner_uid != d.owner_uid
        || identity.boot_identity != d.boot_identity
        || identity.start_identity.trim().is_empty()
    {
        return Err(invalid(
            "terminal registered identity is from another owner or boot",
        ));
    }
    Ok(identity)
}
fn control_holds(
    tx: &Transaction<'_>,
    d: &DaemonStateRow,
    allocation: &TerminalAllocationRecord,
) -> Result<(), StoreError> {
    let c = &allocation.context;
    validate_pools(tx, &c.preparation.auxiliary)?;
    for ((pool, kind), id) in pool_bindings(&c.preparation.auxiliary).into_iter().zip([
        c.host_reservation_id,
        c.child_reservation_id,
        c.pty_reservation_id,
    ]) {
        let (owner_type, owner) = if kind == "pty" {
            ("terminal", c.terminal_id.to_string())
        } else {
            ("process", c.process_id.to_string())
        };
        let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM capacity_reservations WHERE reservation_id=?1 AND pool_id=?2 AND owner_type=?3 AND owner_id=?4 AND amount=1 AND admission_class IS NULL AND state IN ('held','reconciling') AND authority_generation=?5 AND daemon_epoch BETWEEN ?6 AND ?7)",params![id.to_string(),pool.to_string(),owner_type,owner,d.authority_generation.to_string(),integer(c.daemon_epoch.as_u64())?,integer(d.daemon_epoch.as_u64())?],|row|row.get(0))?;
        if !valid {
            return Err(invalid(
                "terminal transfer must retain its original capacity holds",
            ));
        }
    }
    Ok(())
}
fn control_runtime(
    tx: &Transaction<'_>,
    now: TimestampMs,
    allocation: &TerminalAllocationRecord,
) -> Result<TerminalRuntimeSettings, StoreError> {
    let settings = crate::projects_settings::read_settings_conn(
        tx,
        now,
        crate::SettingsScopeKind::User,
        "default",
    )?;
    let raw = settings
        .extra_typed
        .get("terminal_runtime")
        .ok_or_else(|| invalid("terminal runtime is not configured"))?;
    let runtime: TerminalRuntimeSettings = serde_json::from_value(raw.clone())?;
    runtime.validate()?;
    if runtime.pools() != allocation.context.preparation.auxiliary {
        return Err(invalid("terminal transfer pool identities changed"));
    }
    Ok(runtime)
}

struct ValidatedControlTarget {
    runtime: TerminalRuntimeSettings,
    mission_revision: Revision,
    identity: TerminalProcessIdentity,
    previous: ControlLease,
    next_fence: Fence,
    expired_control: Option<unleash_protocol::ExpiredControlSource>,
}

fn validate_control_target(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    d: &DaemonStateRow,
    now: TimestampMs,
    request: &RegisteredTerminalControl,
    allocation: &TerminalAllocationRecord,
    lease_id: &str,
) -> Result<ValidatedControlTarget, StoreError> {
    let original = &allocation.context;
    let principal = &original.principal_id;
    let TerminalAllocationScope::ProjectConfiguration { project_id, .. } =
        original.preparation.scope;
    let runtime = control_runtime(tx, now, allocation)?;
    let mission_revision:i64=tx.query_row("SELECT revision FROM missions WHERE mission_id=?1 AND project_id=?2 AND owner_kind='user' AND owner_user_id=?3 AND state IN ('ready','active')",params![original.preparation.mission_id.to_string(),project_id.to_string(),principal.as_str()],|row|row.get(0))?;
    let mut scoped = original.preparation.clone();
    scoped.scope = TerminalAllocationScope::ProjectConfiguration {
        project_id,
        revision: request.scope_revision,
    };
    scoped.mission_revision = Revision::new(
        u64::try_from(mission_revision)
            .map_err(|_| invalid("terminal mission revision invalid"))?,
    );
    scoped.lease_ttl_ms = runtime.lease_ttl_ms;
    validate_preparation(tx, now, &scoped, &original.actor_id, principal)?;
    control_holds(tx, d, allocation)?;
    let identity = control_identity(tx, d, allocation)?;
    let previous = control_lease(tx, lease_id.parse()?)?;
    let release_source =
        terminal_release::qualified_source(tx, config, d, allocation, previous.lease_id)?;
    let expired_control = terminal_expiry::prepare_source(tx, d, now, allocation, &previous)?;
    if previous.daemon_epoch == d.daemon_epoch
        && release_source.is_none()
        && expired_control.is_none()
    {
        return Err(stale(
            "registered terminal transfer requires a successor daemon epoch",
        ));
    }
    let resource_key = key(&original.preparation)?;
    if previous.authority_generation != d.authority_generation
        || previous.boot_identity != d.boot_identity
        || previous.resource_kind != "terminal"
        || previous.resource_key != resource_key
        || previous.owner_type != "principal"
        || previous.owner_id != principal.as_str()
        || previous.daemon_epoch > d.daemon_epoch
        || !["held", "suspect", "reconciling", "released", "revoked"]
            .contains(&previous.state.as_str())
    {
        return Err(invalid("terminal previous lease is not attributable"));
    }
    let active:Option<String>=tx.query_row("SELECT lease_id FROM resource_leases WHERE authority_generation=?1 AND resource_kind='terminal' AND resource_key=?2 AND state IN ('held','suspect','reconciling')",params![d.authority_generation.to_string(),resource_key],|row|row.get(0)).optional()?;
    if active.is_some_and(|id| id != previous.lease_id.to_string()) {
        return Err(StoreError::CapacityBlocked(
            "terminal lease belongs to another controller".into(),
        ));
    }
    let last:i64=tx.query_row("SELECT last_fence FROM resource_fences WHERE authority_generation=?1 AND resource_kind='terminal' AND resource_key=?2",params![d.authority_generation.to_string(),resource_key],|row|row.get(0))?;
    let next_fence = Fence::new(
        u64::try_from(
            last.checked_add(1)
                .ok_or_else(|| invalid("terminal fence exhausted"))?,
        )
        .map_err(|_| invalid("terminal fence invalid"))?,
    );
    if next_fence <= previous.fence {
        return Err(stale("terminal resource fence is inconsistent"));
    }
    Ok(ValidatedControlTarget {
        runtime,
        mission_revision: scoped.mission_revision,
        identity,
        previous,
        next_fence,
        expired_control,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Authenticated command identities and one transfer transaction"
)]
pub(crate) fn prepare_control_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    d: &DaemonStateRow,
    now: TimestampMs,
    request: &RegisteredTerminalControl,
    receipt: ReceiptId,
    command: unleash_domain::CommandId,
    actor: &ActorId,
    caller: &CallerAuthority,
    project: Option<ProjectId>,
    expected: Revision,
    events: &mut Vec<EventAppendSpec>,
) -> Result<Revision, StoreError> {
    terminal_release::guard_pending(tx, request.terminal_id)?;
    if d.mode != unleash_domain::DaemonMode::Ready
        || config
            .clock_uncertain
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(invalid(
            "terminal control requires ready V012 authority and a reliable clock",
        ));
    }
    let allocation = read_conn(tx, request.terminal_id)?
        .ok_or_else(|| invalid("registered terminal allocation missing"))?;
    let original = &allocation.context;
    let principal = principal(tx, actor)?;
    let TerminalAllocationScope::ProjectConfiguration { project_id, .. } =
        original.preparation.scope;
    if original.authority_generation != d.authority_generation
        || original.daemon_boot_identity != d.boot_identity
        || actor != &original.actor_id
        || principal != original.principal_id
        || project != Some(project_id)
        || request.process_run_uuid != original.process_run_uuid
    {
        return Err(invalid("terminal control lineage, actor or scope differs"));
    }
    let (lease_id, current): (String, i64) = tx.query_row(
        "SELECT lease_id,control_revision FROM terminal_sessions WHERE terminal_id=?1",
        [request.terminal_id.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let revision = Revision::new(
        u64::try_from(current).map_err(|_| invalid("terminal control revision invalid"))?,
    );
    if expected != revision {
        return Err(StoreError::RevisionConflict {
            current_revision: revision,
            expected_revision: expected,
            command_id: Some(command),
        });
    }
    ensure_no_pending_transfer(tx, request.terminal_id)?;
    let ValidatedControlTarget {
        runtime,
        mission_revision,
        identity,
        previous,
        next_fence,
        expired_control,
    } = validate_control_target(tx, config, d, now, request, &allocation, &lease_id)?;
    let (policy_revision, security_policy_digest) = policy(tx, project_id)?;
    let context = TerminalControlContext {
        schema_version: 1,
        command_id: command,
        receipt_id: receipt,
        action_id: ActionId::from_uuid(config.id_generator.new_uuid()),
        terminal_id: request.terminal_id,
        initial_action_id: original.action_id,
        initial_context_digest: allocation.context_digest,
        host_id: original.host_id,
        process_id: original.process_id,
        process_run_uuid: original.process_run_uuid,
        actor_id: actor.clone(),
        principal_id: principal,
        authority_generation: d.authority_generation,
        daemon_epoch: d.daemon_epoch,
        daemon_boot_identity: d.boot_identity.clone(),
        project_id,
        scope_revision: request.scope_revision,
        mission_id: original.preparation.mission_id,
        mission_revision,
        policy_revision,
        security_policy_digest,
        runtime_settings_digest: canonical_sha256(&runtime)?,
        previous_lease_id: previous.lease_id,
        previous_epoch: previous.daemon_epoch,
        previous_fence: previous.fence,
        next_lease_id: LeaseId::from_uuid(config.id_generator.new_uuid()),
        next_fence,
        previous_control_revision: revision,
        expires_at_ms: TimestampMs::new(
            now.as_i64()
                .checked_add(runtime.lease_ttl_ms)
                .ok_or_else(|| invalid("terminal control deadline overflow"))?,
        ),
        expected_os_identity: identity,
        release_source: terminal_release::qualified_source(
            tx,
            config,
            d,
            &allocation,
            previous.lease_id,
        )?,
        expired_control,
    };
    let digest = canonical_sha256(&context)?;
    terminal_renewal_recovery::link_transfer_tx(tx, (config, d), now, &context, caller, events)?;
    tx.execute("INSERT INTO terminal_control_intents(action_id,terminal_id,receipt_id,command_id,actor_id,principal_id,authority_generation,daemon_epoch,context_digest,context_json,previous_lease_id,next_lease_id,next_fence,state,revision) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'prepared',1)",params![context.action_id.to_string(),context.terminal_id.to_string(),receipt.to_string(),command.to_string(),actor.as_str(),context.principal_id.as_str(),d.authority_generation.to_string(),integer(d.daemon_epoch.as_u64())?,digest.to_string(),serde_json::to_string(&context)?,previous.lease_id.to_string(),context.next_lease_id.to_string(),integer(next_fence.as_u64())?])?;
    events.push(EventAppendSpec {event_type:"TerminalControlPrepared".into(),aggregate_type:AggregateKind::TerminalControlIntent,aggregate_id:context.action_id.as_uuid(),aggregate_revision:Revision::new(1),project_id:Some(project_id),correlation_id:request.terminal_id.as_uuid(),causation_kind:EventCausationKind::Command,causation_id:None,payload:json!({"terminal_id":request.terminal_id,"process_run_uuid":request.process_run_uuid,"control_revision":revision,"state":"preparing","reused":true}).as_object().cloned().ok_or_else(||invalid("terminal control event invalid"))?,sensitivity:Sensitivity::Project,outbox_destinations:vec!["clients".into(),"harness".into()]});
    Ok(revision)
}

fn ensure_no_pending_transfer(
    tx: &Transaction<'_>,
    terminal: TerminalId,
) -> Result<(), StoreError> {
    let pending = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM terminal_control_intents
         WHERE terminal_id=?1 AND state IN ('prepared','handshake_resolved','outcome_unknown'))",
        [terminal.to_string()],
        |row| row.get::<_, bool>(0),
    )?;
    if pending {
        return Err(StoreError::CapacityBlocked(
            "terminal control transfer requires observation or disposition".into(),
        ));
    }
    Ok(())
}

/// Non-secret environment explicitly configured by an authenticated administrator.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalEnvironmentProfile {
    /// Stable identifier, unique within the active configuration.
    pub profile_id: String,
    /// Immutable version of this profile.
    pub version: u64,
    /// Explicit, closed locale/terminal values; never an inherited environment.
    pub variables: std::collections::BTreeMap<String, String>,
}
impl std::fmt::Debug for TerminalEnvironmentProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalEnvironmentProfile")
            .field("profile_id", &self.profile_id)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}
impl TerminalEnvironmentProfile {
    /// Digest of the complete explicit profile, including its values.
    /// # Errors
    /// Returns a canonical serialization error.
    pub fn digest(&self) -> Result<Sha256Digest, StoreError> {
        Ok(canonical_sha256(self)?)
    }
}

/// Version-one global terminal settings, persisted by the existing `SetSettings` CAS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalRuntimeSettings {
    /// Closed format version.
    pub schema_version: u32,
    /// Explicit non-secret profiles; no implicit default profile exists.
    pub profiles: Vec<TerminalEnvironmentProfile>,
    /// Auxiliary host limit, distinct from execution admission.
    pub max_hosts: u32,
    /// Auxiliary child limit.
    pub max_processes: u32,
    /// Auxiliary PTY limit.
    pub max_ptys: u32,
    /// Explicit lease TTL in milliseconds.
    pub lease_ttl_ms: i64,
}
impl TerminalRuntimeSettings {
    /// Validate the closed initial profile namespace and finite non-secret values.
    /// # Errors
    /// Refuses missing/duplicate profiles, secrets, unknown fields or unsafe bounds.
    pub fn validate(&self) -> Result<(), StoreError> {
        let mut ids = std::collections::BTreeSet::new();
        if self.schema_version != 1
            || !(1..=16).contains(&self.profiles.len())
            || [self.max_hosts, self.max_processes, self.max_ptys]
                .iter()
                .any(|n| !(1..=50).contains(n))
            || !(1000..=300_000).contains(&self.lease_ttl_ms)
        {
            return Err(invalid("invalid terminal runtime settings"));
        }
        for p in &self.profiles {
            if p.profile_id.is_empty()
                || p.profile_id.len() > 64
                || !p.profile_id.bytes().enumerate().all(|(i, b)| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || (i > 0 && b"._-".contains(&b))
                })
                || !ids.insert(&p.profile_id)
                || !(1..=9_007_199_254_740_991).contains(&p.version)
                || p.variables.is_empty()
                || p.variables.len() > 4
            {
                return Err(invalid("invalid terminal environment profile"));
            }
            for (key, value) in &p.variables {
                let allowed = match key.as_str() {
                    "LANG" | "LC_ALL" => {
                        ["C", "C.UTF-8", "en_US.UTF-8", "fr_FR.UTF-8"].contains(&value.as_str())
                    }
                    "TERM" => {
                        ["xterm", "xterm-256color", "vt100", "dumb"].contains(&value.as_str())
                    }
                    "TZ" => value == "UTC",
                    _ => false,
                };
                if !allowed {
                    return Err(invalid(
                        "terminal profile contains an unsupported environment value",
                    ));
                }
            }
        }
        Ok(())
    }
    /// Stable identities of the three configured global auxiliary pools.
    #[must_use]
    pub const fn pools(&self) -> TerminalAuxiliaryPools {
        TerminalAuxiliaryPools {
            host: TERMINAL_HOST_POOL_ID,
            child: TERMINAL_CHILD_POOL_ID,
            pty: TERMINAL_PTY_POOL_ID,
        }
    }
}

/// Private transport between the authenticated producer and the configuration writer.
/// It is never accepted from the public IPC payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedTerminalEnvironment {
    profile_id: String,
    version: u64,
    digest: Sha256Digest,
    pin_id: String,
    object_generation: i64,
}

pub(crate) fn configure_runtime_tx(
    tx: &Transaction<'_>,
    now: TimestampMs,
    next: &TerminalRuntimeSettings,
    previous: Option<&Value>,
    prepared: &[PreparedTerminalEnvironment],
    command_id: unleash_domain::CommandId,
    ids: &dyn unleash_domain::IdGeneratorPort,
) -> Result<(), StoreError> {
    next.validate()?;
    if let Some(old) = previous {
        let old: TerminalRuntimeSettings = serde_json::from_value(old.clone())?;
        for p in &next.profiles {
            if let Some(prior) = old.profiles.iter().find(|v| v.profile_id == p.profile_id)
                && (p.version < prior.version || (p.version == prior.version && p != prior))
            {
                return Err(invalid("terminal profile version is immutable"));
            }
        }
    }
    if prepared.len() != next.profiles.len() {
        return Err(invalid(
            "terminal environments were not prepared by the service",
        ));
    }
    for p in &next.profiles {
        let digest = p.digest()?.to_string();
        let highest:i64=tx.query_row("SELECT COALESCE(MAX(CAST(source_field AS INTEGER)),0) FROM object_references WHERE owner_kind='terminal_environment' AND owner_id=?1",[&p.profile_id],|r|r.get(0))?;
        if integer(p.version)? < highest {
            return Err(invalid("terminal profile version cannot decrease"));
        }
        let conflict:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM object_references WHERE owner_kind='terminal_environment' AND owner_id=?1 AND source_field=?2 AND object_hash!=?3)",params![p.profile_id,p.version.to_string(),digest],|r|r.get(0))?;
        if conflict {
            return Err(invalid("terminal environment version is conflicting"));
        }
        let pin = prepared
            .iter()
            .find(|v| {
                v.profile_id == p.profile_id
                    && v.version == p.version
                    && v.digest.to_string() == digest
            })
            .ok_or_else(|| invalid("terminal prepared bytes differ from configuration"))?;
        let owner:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM object_pins WHERE pin_id=?1 AND object_hash=?2 AND owner_kind='terminal_configuration_candidate' AND owner_id=?3 AND state='held')",params![pin.pin_id.as_str(),digest,command_id.to_string()],|r|r.get(0))?;
        if !owner {
            return Err(invalid(
                "terminal prepared pin is not owned by this command",
            ));
        }
        crate::objects::tx_publish_object_reference(
            tx,
            ids,
            now,
            &crate::PublishObjectReferenceRequest {
                pin_id: pin.pin_id.clone(),
                object_hash: pin.digest,
                object_generation: pin.object_generation,
                owner_kind: "terminal_environment".into(),
                owner_id: p.profile_id.clone(),
                source_field: p.version.to_string(),
            },
        )?;
    }
    for ((id, kind), limit) in pool_bindings(&next.pools()).into_iter().zip([
        next.max_hosts,
        next.max_processes,
        next.max_ptys,
    ]) {
        let occupation:i64=tx.query_row("SELECT COALESCE(SUM(amount),0) FROM capacity_reservations WHERE pool_id=?1 AND state IN ('held','reconciling')",[id.to_string()],|r|r.get(0))?;
        if occupation > i64::from(limit) {
            return Err(invalid("terminal limit is below held capacity"));
        }
        tx.execute("INSERT INTO capacity_pools(pool_id,pool_kind,scope_key,unit,requested_limit,effective_limit,admissions_frozen,hard_limit,revision) VALUES(?1,?2,'global','slot',?3,?3,0,50,1) ON CONFLICT(pool_id) DO UPDATE SET requested_limit=excluded.requested_limit,effective_limit=excluded.effective_limit,revision=capacity_pools.revision+1",params![id.to_string(),kind,limit])?;
    }
    Ok(())
}

impl crate::UnleashStore {
    /// Read and validate the actual user/default terminal configuration.
    /// # Errors
    /// Missing or invalid configuration is refused, never filled with defaults.
    pub fn terminal_runtime_settings(&self) -> Result<TerminalRuntimeSettings, StoreError> {
        let settings = self.read_settings(crate::SettingsScopeKind::User, "default")?;
        let raw = settings
            .extra_typed
            .get("terminal_runtime")
            .ok_or_else(|| invalid("terminal runtime is not configured"))?;
        let cfg: TerminalRuntimeSettings = serde_json::from_value(raw.clone())?;
        cfg.validate()?;
        Ok(cfg)
    }
    /// Prepare explicit profile bytes without reserving the immutable version.
    /// # Errors
    /// Refuses invalid bytes. Publication belongs exclusively to the accepted `SetSettings` transaction.
    pub fn prepare_terminal_environment(
        &self,
        p: &TerminalEnvironmentProfile,
        command: unleash_domain::CommandId,
    ) -> Result<PreparedTerminalEnvironment, StoreError> {
        let bytes = unleash_protocol::canonicalize_to_vec(p)?;
        let hash = p.digest()?;
        let handle = self.prepare_object(crate::PrepareObjectRequest {
            object_hash: hash,
            byte_length: bytes.len() as u64,
            media_type: "application/json".into(),
            owner_kind: "terminal_configuration_candidate".into(),
            owner_id: command.to_string(),
        })?;
        self.write_prepared_object_bytes(&handle, &bytes)?;
        let record = self.object_record(hash)?;
        crate::objects::verify_object_file_before_publish(
            self.config(),
            &record.relative_path,
            hash,
        )?;
        Ok(PreparedTerminalEnvironment {
            profile_id: p.profile_id.clone(),
            version: p.version,
            digest: hash,
            pin_id: handle.pin_id,
            object_generation: handle.object_generation,
        })
    }
}

/// Source de portée authentifiée du sous-chemin humain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TerminalAllocationScope {
    /// Configuration du projet de la mission, relue dans le writer.
    ProjectConfiguration {
        /// Projet durable.
        project_id: ProjectId,
        /// Révision exacte.
        revision: Revision,
    },
}

/// Référence d'environnement qualifiée par le resolver serveur ; aucun secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalEnvironmentRef {
    /// Identité du profil effectif.
    pub profile_id: String,
    /// Version exacte du profil.
    pub version: u64,
    /// Objet publié représentant ce profil, sans valeur secrète.
    pub digest: Sha256Digest,
}

/// Spécification normalisée de ce premier sous-chemin, sans worktree implicite.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizedTerminalProcessSpec {
    /// Programme absolu résolu ; aucun shell implicite.
    pub program: String,
    /// Arguments exacts.
    pub arguments: Vec<String>,
    /// Chemin relatif demandé dans la racine de projet.
    pub requested_cwd: String,
    /// Chemin canonique qualifié par le resolver.
    pub cwd_canonical: String,
    /// Profil d'environnement exact, jamais un environnement vide déduit.
    pub environment: TerminalEnvironmentRef,
    /// Lignes PTY.
    pub rows: u16,
    /// Colonnes PTY.
    pub cols: u16,
    /// Readiness `process_started`, délai borné par le serveur.
    pub readiness_timeout_ms: u64,
}

/// Pools auxiliaires préalablement configurés ; aucun défaut chiffré implicite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalAuxiliaryPools {
    /// Pool `process_host` global, unité `slot`.
    pub host: PoolId,
    /// Pool `process` global, unité `slot`.
    pub child: PoolId,
    /// Pool `pty` global, unité `slot`.
    pub pty: PoolId,
}

/// Paramètres résolus par un service authentifié, distincts du payload client.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalAllocationPreparation {
    /// Mission réelle.
    pub mission_id: MissionId,
    /// Révision de mission à relire.
    pub mission_revision: Revision,
    /// Portée configurée réelle.
    pub scope: TerminalAllocationScope,
    /// Propriété exclusive dans la mission.
    pub purpose_key: String,
    /// Commande et environnement qualifiés par le resolver.
    pub process_spec: NormalizedTerminalProcessSpec,
    /// Réserves auxiliaires séparées du pool d'exécution.
    pub auxiliary: TerminalAuxiliaryPools,
    /// TTL effectif fourni par la configuration serveur.
    pub lease_ttl_ms: i64,
}

impl std::fmt::Debug for TerminalAllocationPreparation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalAllocationPreparation")
            .field("mission_id", &self.mission_id)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}
impl TerminalAllocationPreparation {
    /// Payload demandé correspondant à cette résolution (premier sous-chemin).
    #[must_use]
    pub fn command_payload(&self) -> Value {
        let TerminalAllocationScope::ProjectConfiguration {
            project_id,
            revision,
        } = self.scope;
        json!({"mission_id":self.mission_id,"invocation_id":null,"purpose_key":self.purpose_key,"reuse_policy":"reuse_compatible","scope_id":project_id.to_string(),"scope_revision":revision,"worktree_id":null,"cwd":self.process_spec.requested_cwd,"program":self.process_spec.program,"arguments":self.process_spec.arguments,"environment_profile_id":self.process_spec.environment.profile_id,"pty":{"rows":self.process_spec.rows,"cols":self.process_spec.cols},"readiness":{"kind":"process_started","timeout_ms":self.process_spec.readiness_timeout_ms}})
    }
}

/// Identités et autorité figées ; les IDs OS restent absents.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalAllocationContext {
    /// Version du document.
    pub schema_version: u32,
    /// Terminal logique stable.
    pub terminal_id: TerminalId,
    /// Processus logique stable.
    pub process_id: ProcessId,
    /// Génération physique planifiée, sans preuve de spawn.
    pub process_run_uuid: ProcessRunUuid,
    /// Host planifié, sans preuve de présence.
    pub host_id: HostId,
    /// Action allouée, créée seulement à Authorizing.
    pub action_id: ActionId,
    /// Reçu causal authentique.
    pub receipt_id: ReceiptId,
    /// Acteur authentifié.
    pub actor_id: ActorId,
    /// Principal résolu depuis cet acteur.
    pub principal_id: ActorId,
    /// Lignée de préparation.
    pub authority_generation: AuthorityGeneration,
    /// Incarnation de préparation.
    pub daemon_epoch: DaemonEpoch,
    /// Boot du daemon, jamais une identité de processus observée.
    pub daemon_boot_identity: String,
    /// Bail de ressource distinct du fence broker.
    pub lease_id: LeaseId,
    /// Fence de ressource.
    pub resource_fence: Fence,
    /// Expiration initiale du bail.
    pub lease_expires_at: TimestampMs,
    /// Réservation host.
    pub host_reservation_id: ReservationId,
    /// Réservation enfant.
    pub child_reservation_id: ReservationId,
    /// Réservation PTY.
    pub pty_reservation_id: ReservationId,
    /// Résolution immuable.
    pub preparation: TerminalAllocationPreparation,
    /// Révision de politique de sécurité exacte.
    pub policy_revision: Revision,
    /// Snapshot de sécurité effectivement lu.
    pub security_policy_digest: Sha256Digest,
}

/// État de la préparation, distinct de l'état OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalAllocationState {
    /// IDs et ressources réservés ; aucun lancement.
    Allocated,
    /// Marqueur consommé une fois ; inspection seulement en cas d'ACK perdu.
    LaunchResolved,
    /// Retrait sous observation qualifiée par un futur port interne.
    Retired,
}

/// Lecture interne et autorité figée.
#[derive(Clone, PartialEq, Eq)]
pub struct TerminalAllocationRecord {
    /// Document exact.
    pub context: TerminalAllocationContext,
    /// Digest canonique également utilisé comme payload broker.
    pub context_digest: Sha256Digest,
    /// État de préparation.
    pub state: TerminalAllocationState,
    /// Révision CAS.
    pub revision: Revision,
    /// Marqueur consommé éventuel.
    pub dispatch_id: Option<DispatchId>,
    /// État broker observé dans le même snapshot.
    pub action_state: Option<ActionState>,
    /// Observation liée au retrait, conservée historiquement.
    pub retirement_evidence_id: Option<String>,
}
impl std::fmt::Debug for TerminalAllocationRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalAllocationRecord")
            .field("terminal_id", &self.context.terminal_id)
            .field("context_digest", &self.context_digest)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}
impl TerminalAllocationRecord {
    /// Empreinte exacte autorisée.
    #[must_use]
    pub const fn payload_digest(&self) -> Sha256Digest {
        self.context_digest
    }
    /// Référence native du terminal logique.
    #[must_use]
    pub fn resource_refs(&self) -> Value {
        json!([{"kind":"terminal","value":self.context.terminal_id}])
    }
}

/// Résolution interne avant effet ; le client ne produit pas cette autorité.
#[derive(Debug, Clone)]
pub struct ResolveTerminalLaunchRequest {
    /// Terminal exact.
    pub terminal_id: TerminalId,
    /// Génération exacte.
    pub process_run_uuid: ProcessRunUuid,
    /// Action exacte.
    pub action_id: ActionId,
    /// Dispatch exact.
    pub dispatch_id: DispatchId,
    /// Autorité active, vérifiée avant lecture.
    pub authority_generation: AuthorityGeneration,
    /// Révision CAS.
    pub expected_revision: Revision,
    /// Document exact.
    pub context_digest: Sha256Digest,
    /// Payload exact.
    pub payload_digest: Sha256Digest,
    /// Autorité authentifiée du service.
    pub caller: CallerAuthority,
    /// Bail exact porté par la préparation.
    pub lease: FenceAssertion,
}

/// Résolution unique remise au daemon ; aucune opération OS dans le Store.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedTerminalLaunch {
    /// Préparation exacte consommée.
    pub allocation: TerminalAllocationRecord,
}
impl std::fmt::Debug for ResolvedTerminalLaunch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedTerminalLaunch")
            .field("allocation", &self.allocation)
            .finish()
    }
}

use crate::commands::{ensure_scope_not_frozen_tx, read_daemon_state_conn};
use crate::leases::{LeaseLineageCtx, tx_acquire_lease, tx_validate_lease_fence};
use crate::policies_secrets::{
    SubjectKind, ensure_subject_not_blocked_tx, read_policy_summary_conn, require_security_admin,
};
use crate::{
    AggregateKind, BrokerCause, BrokerIntent, CapacityReservationRequest, CommandMutation,
    CommitCommandRequest, DaemonStateRow, EventAppendSpec, StoreConfig,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use unleash_protocol::{EventCausationKind, Sensitivity, canonical_sha256};
fn invalid(message: &'static str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: message.to_owned(),
    }
}
fn stale(message: &'static str) -> StoreError {
    StoreError::StaleFence {
        message: message.to_owned(),
    }
}
fn integer(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| invalid("terminal integer out of range"))
}
fn key(prep: &TerminalAllocationPreparation) -> Result<String, StoreError> {
    Ok(format!(
        "terminal-purpose:{}",
        canonical_sha256(&json!({"mission_id":prep.mission_id,"purpose_key":prep.purpose_key}))?
    ))
}
fn valid_ref(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
}

pub(crate) fn validate_command(
    tx: &Transaction<'_>,
    req: &CommitCommandRequest,
) -> Result<(), StoreError> {
    if let CommandMutation::AttestHistoricalTerminalRelease { caller, .. } = &req.mutation {
        return terminal_release_history::route::validate_command(req, caller);
    }
    if let CommandMutation::DisposeTerminalRelease { caller } = &req.mutation {
        return terminal_release_history::disposition::validate_command(req, caller);
    }
    if req.envelope.command_type == "ReconcileProcess" {
        return Err(invalid(
            "historical release reconciliation mutation missing",
        ));
    }
    if let CommandMutation::PrepareTerminalRelease { caller, request } = &req.mutation {
        return terminal_release::validate_command(req, caller, request);
    }
    if req.envelope.command_type == "ReleaseTerminal" {
        return Err(invalid("terminal release mutation missing"));
    }
    if let CommandMutation::PrepareTerminalResize { caller, request } = &req.mutation {
        return terminal_renewal::validate_resize_command(req, caller, request);
    }
    if req.envelope.command_type == "ResizeTerminal" {
        return Err(invalid("terminal resize mutation missing"));
    }
    if let CommandMutation::PrepareTerminalInput { caller, request } = &req.mutation {
        return terminal_input_writer::validate_command(req, caller, request);
    }
    if req.envelope.command_type == "SendTerminalInput" {
        return Err(invalid("terminal input mutation missing"));
    }
    if let CommandMutation::PrepareTerminalControl { caller, request } = &req.mutation {
        if req.target_aggregate != AggregateKind::TerminalControl
            || req.envelope.command_type != "AcquireTerminal"
            || req.envelope.aggregate_id != request.terminal_id.as_uuid()
            || req.envelope.project_id.is_none()
            || caller.actor_id != req.actor_id
            || !matches!(
                caller.role,
                crate::CallerRole::PolicyAdmin | crate::CallerRole::HumanOperator
            )
            || req.operation_id.is_some()
            || req.result_ref.is_some()
            || !req.events.is_empty()
            || !req.capacity_reservations.is_empty()
            || !req.budget_reservations.is_empty()
            || serde_json::to_value(request)?.as_object() != Some(&req.envelope.payload)
        {
            return Err(invalid(
                "registered terminal command identity or closed payload invalid",
            ));
        }
        return Ok(());
    }
    let CommandMutation::PrepareTerminalAllocation {
        terminal_id,
        caller,
        preparation,
    } = &req.mutation
    else {
        if req.envelope.command_type == "AcquireTerminal" {
            return Err(invalid("terminal allocation mutation missing"));
        }
        return Ok(());
    };
    validate_prepare_terminal_allocation(tx, req, *terminal_id, caller, preparation)
}

fn validate_prepare_terminal_allocation(
    tx: &Transaction<'_>,
    req: &CommitCommandRequest,
    terminal_id: TerminalId,
    caller: &CallerAuthority,
    preparation: &TerminalAllocationPreparation,
) -> Result<(), StoreError> {
    let check_res: Result<bool, StoreError> = (|| {
        require_security_admin(caller, "AcquireTerminal")?;
        let TerminalAllocationScope::ProjectConfiguration { project_id, .. } = preparation.scope;
        if caller.actor_id != req.actor_id
            || req
                .envelope
                .actor_ref
                .as_ref()
                .is_some_and(|a| a != req.actor_id.as_str())
            || req.envelope.command_type != "AcquireTerminal"
            || req.target_aggregate != AggregateKind::TerminalAllocation
            || req.envelope.aggregate_id != terminal_id.as_uuid()
            || terminal_id.as_uuid().is_nil()
            || req.envelope.expected_revision != Revision::INITIAL
            || req.envelope.project_id != Some(project_id)
            || !req.events.is_empty()
            || !req.capacity_reservations.is_empty()
            || !req.budget_reservations.is_empty()
            || req.fence_assertion.is_some()
            || serde_json::to_value(&req.envelope.payload)? != preparation.command_payload()
        {
            return Err(invalid(
                "terminal allocation envelope differs from resolved request",
            ));
        }
        let digest = canonical_sha256(preparation)?.to_string();
        let prior: Option<(String, String)> = tx
            .query_row(
                "SELECT t.terminal_id,t.preparation_digest FROM terminal_allocations t JOIN command_receipts c ON c.receipt_id=t.receipt_id WHERE c.actor_id=?1 AND c.command_id=?2",
                params![req.actor_id.as_str(), req.envelope.command_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((id, old)) = &prior
            && (id != &terminal_id.to_string() || old != &digest)
        {
            return Err(StoreError::IdempotencyConflict {
                command_id: req.envelope.command_id,
            });
        }
        Ok(prior.is_some())
    })();
    match check_res {
        Ok(true) => {
            clear_ephemeral_arg_redaction_canaries(terminal_id);
            Ok(())
        }
        Ok(false) => Ok(()),
        Err(err) => {
            clear_ephemeral_arg_redaction_canaries(terminal_id);
            Err(err)
        }
    }
}
fn policy(
    tx: &Transaction<'_>,
    project: ProjectId,
) -> Result<(Revision, Sha256Digest), StoreError> {
    let s = read_policy_summary_conn(tx, Some(project))?;
    let rev = s
        .global_policy
        .as_ref()
        .map_or(Revision::INITIAL, |p| p.revision)
        .max(
            s.project_policy
                .as_ref()
                .map_or(Revision::INITIAL, |p| p.revision),
        );
    Ok((
        rev,
        canonical_sha256(
            &json!({"schema_version":1,"global_policy":s.global_policy,"project_policy":s.project_policy,"guard_config":s.guard_config}),
        )?,
    ))
}
fn validate_preparation(
    tx: &Transaction<'_>,
    now: TimestampMs,
    prep: &TerminalAllocationPreparation,
    actor: &ActorId,
    principal: &ActorId,
) -> Result<(), StoreError> {
    use std::path::{Component, Path};
    let TerminalAllocationScope::ProjectConfiguration {
        project_id,
        revision,
    } = prep.scope;
    let (root,current,owner,mission_revision,state):(Option<String>,i64,String,i64,String)=tx.query_row("SELECT p.primary_root_path,p.revision,m.owner_user_id,m.revision,m.state FROM missions m JOIN projects p ON p.project_id=m.project_id WHERE m.mission_id=?1 AND m.project_id=?2 AND p.state='active' AND m.owner_kind='user'",params![prep.mission_id.to_string(),project_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?.ok_or_else(||invalid("terminal mission/project scope absent"))?;
    if current != integer(revision.as_u64())?
        || mission_revision != integer(prep.mission_revision.as_u64())?
        || owner != principal.as_str()
        || !["ready", "active"].contains(&state.as_str())
    {
        return Err(invalid(
            "terminal mission, owner or project revision changed",
        ));
    }
    ensure_scope_not_frozen_tx(tx, Some(project_id), None, None)?;
    for id in [principal.as_str(), actor.as_str()] {
        ensure_subject_not_blocked_tx(tx, SubjectKind::Actor, id, Some(project_id)).map_err(
            |e| match e {
                StoreError::CapabilityDenied { reason, .. } => StoreError::CapabilityDenied {
                    reason,
                    message: "terminal subject suspended or revoked".to_owned(),
                },
                other => other,
            },
        )?;
    }
    let s = &prep.process_spec;
    // Every new preparation/launch re-reads configured authority under the
    // writer transaction. Historical lookup, disposition and exact replay do
    // not call this guard and never manufacture a new environment grant.
    let settings = crate::projects_settings::read_settings_conn(
        tx,
        now,
        crate::SettingsScopeKind::User,
        "default",
    )?;
    let raw = settings
        .extra_typed
        .get("terminal_runtime")
        .ok_or_else(|| invalid("terminal runtime is not configured"))?;
    let runtime: TerminalRuntimeSettings = serde_json::from_value(raw.clone())?;
    runtime.validate()?;
    let profile = runtime
        .profiles
        .iter()
        .find(|p| p.profile_id == s.environment.profile_id && p.version == s.environment.version)
        .ok_or_else(|| invalid("terminal configured profile changed"))?;
    if profile.digest()? != s.environment.digest
        || runtime.pools() != prep.auxiliary
        || runtime.lease_ttl_ms != prep.lease_ttl_ms
    {
        return Err(invalid(
            "terminal configured scope, profile or pools changed",
        ));
    }
    let bound:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM object_references WHERE owner_kind='terminal_environment' AND owner_id=?1 AND source_field=?2 AND object_hash=?3 AND state='live')",params![profile.profile_id,profile.version.to_string(),s.environment.digest.to_string()],|r|r.get(0))?;
    if !bound {
        return Err(invalid(
            "terminal configured profile has no durable reference",
        ));
    }
    let root = root.ok_or_else(|| invalid("terminal primary project root absent"))?;
    let relative = Path::new(&s.requested_cwd);
    if !Path::new(&root).is_absolute()
        || !Path::new(&s.program).is_absolute()
        || !Path::new(&s.cwd_canonical).is_absolute()
        || relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        || Path::new(&root).join(relative) != Path::new(&s.cwd_canonical)
        || [s.program.as_str(), s.cwd_canonical.as_str()]
            .iter()
            .any(|s| s.contains('\0'))
        || s.arguments.iter().any(|a| a.contains('\0'))
        || !(1..=500).contains(&s.rows)
        || !(1..=1000).contains(&s.cols)
        || s.readiness_timeout_ms == 0
        || i64::try_from(s.readiness_timeout_ms).is_err()
        || prep.lease_ttl_ms <= 0
        || i64::try_from(s.readiness_timeout_ms).is_ok_and(|ms| ms > prep.lease_ttl_ms)
        || !valid_ref(&prep.purpose_key)
        || !valid_ref(&s.environment.profile_id)
        || s.environment.version == 0
    {
        return Err(invalid("terminal normalized process specification invalid"));
    }
    let published: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM object_records WHERE object_hash=?1 AND state='live')",
        [s.environment.digest.to_string()],
        |r| r.get(0),
    )?;
    if !published {
        return Err(invalid(
            "resolved terminal environment object is not published",
        ));
    }
    Ok(())
}
fn principal(tx: &Connection, actor: &ActorId) -> Result<ActorId, StoreError> {
    let id:Option<String>=tx.query_row("SELECT principal_id FROM principals WHERE actor_id=?1 AND principal_kind='user' AND state='active'",[actor.as_str()],|r|r.get(0)).optional()?;
    Ok(ActorId::new(id.ok_or_else(|| {
        invalid("active human terminal principal absent")
    })?)?)
}
fn pool_bindings(p: &TerminalAuxiliaryPools) -> [(PoolId, &'static str); 3] {
    [
        (p.host, "process_host"),
        (p.child, "process"),
        (p.pty, "pty"),
    ]
}
fn validate_pools(tx: &Transaction<'_>, p: &TerminalAuxiliaryPools) -> Result<(), StoreError> {
    if p.host == p.child || p.host == p.pty || p.child == p.pty {
        return Err(invalid("terminal auxiliary roles must use distinct pools"));
    }
    for (id, kind) in pool_bindings(p) {
        let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM capacity_pools WHERE pool_id=?1 AND pool_kind=?2 AND scope_key='global' AND unit='slot' AND admissions_frozen=0 AND effective_limit<=hard_limit AND (SELECT COALESCE(SUM(r.amount),0) FROM capacity_reservations r WHERE r.pool_id=capacity_pools.pool_id AND r.state IN ('held','reconciling'))<=effective_limit)",params![id.to_string(),kind],|r|r.get(0))?;
        if !valid {
            return Err(invalid(
                "terminal auxiliary pool not configured with the expected role",
            ));
        }
    }
    Ok(())
}

fn available_property_key(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    terminal: TerminalId,
    prep: &TerminalAllocationPreparation,
) -> Result<String, StoreError> {
    let taken:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM terminal_allocations WHERE terminal_id=?1 OR (mission_id=?2 AND purpose_key=?3 AND state IN ('allocated','launch_resolved'))) OR EXISTS(SELECT 1 FROM terminal_sessions s WHERE (s.terminal_id=?1 OR (s.mission_id=?2 AND s.purpose_key=?3)) AND NOT EXISTS(SELECT 1 FROM terminal_allocations old JOIN processes p ON p.process_id=s.process_id JOIN actions a ON a.action_id=old.action_id WHERE old.terminal_id=s.terminal_id AND old.state='retired' AND p.process_id=old.process_id AND p.process_run_uuid=old.process_run_uuid AND p.action_id=old.action_id AND p.authority_generation=a.authority_generation AND p.authority_generation=json_extract(old.context_json,'$.authority_generation') AND a.daemon_epoch=json_extract(old.context_json,'$.daemon_epoch') AND a.fence=0 AND a.origin_kind='control_plane' AND a.control_principal_id=old.principal_id AND s.mission_id=old.mission_id AND s.purpose_key=old.purpose_key AND (s.lease_id=old.lease_id OR (old.dispatch_id IS NOT NULL AND old.retirement_evidence_id IS NOT NULL AND EXISTS(SELECT 1 FROM resource_leases ended JOIN resource_leases initial ON initial.lease_id=old.lease_id WHERE ended.lease_id=s.lease_id AND ended.state='released' AND ended.resource_kind='terminal' AND ended.resource_key=initial.resource_key AND ended.owner_type='principal' AND ended.owner_id=old.principal_id AND ended.authority_generation=p.authority_generation))) AND s.owner_agent_id IS NULL AND s.state='exited' AND p.state='exited')) OR EXISTS(SELECT 1 FROM command_receipts WHERE aggregate_id=?1)",params![terminal.to_string(),prep.mission_id.to_string(),prep.purpose_key],|r|r.get(0))?;
    if taken {
        return Err(StoreError::CapacityBlocked(
            "terminal property already reserved; reconciliation or registered acquisition required"
                .to_owned(),
        ));
    }
    let resource_key = key(prep)?;
    let last:Option<i64>=tx.query_row("SELECT last_fence FROM resource_fences WHERE authority_generation=?1 AND resource_kind='terminal' AND resource_key=?2",params![daemon.authority_generation.to_string(),resource_key],|r|r.get(0)).optional()?;
    if last == Some(i64::MAX) {
        return Err(stale("terminal resource fence exhausted"));
    }
    Ok(resource_key)
}
fn ensure_no_registered_resource(
    tx: &Transaction<'_>,
    c: &TerminalAllocationContext,
) -> Result<(), StoreError> {
    let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM terminal_sessions s WHERE (s.terminal_id=?1 OR (s.mission_id=?2 AND s.purpose_key=?3)) AND NOT EXISTS(SELECT 1 FROM terminal_allocations old JOIN processes p ON p.process_id=s.process_id JOIN actions a ON a.action_id=old.action_id WHERE old.terminal_id=s.terminal_id AND old.state='retired' AND p.process_id=old.process_id AND p.process_run_uuid=old.process_run_uuid AND p.action_id=old.action_id AND p.authority_generation=a.authority_generation AND p.authority_generation=json_extract(old.context_json,'$.authority_generation') AND a.daemon_epoch=json_extract(old.context_json,'$.daemon_epoch') AND a.fence=0 AND a.origin_kind='control_plane' AND a.control_principal_id=old.principal_id AND s.mission_id=old.mission_id AND s.purpose_key=old.purpose_key AND (s.lease_id=old.lease_id OR (old.dispatch_id IS NOT NULL AND old.retirement_evidence_id IS NOT NULL AND EXISTS(SELECT 1 FROM resource_leases ended JOIN resource_leases initial ON initial.lease_id=old.lease_id WHERE ended.lease_id=s.lease_id AND ended.state='released' AND ended.resource_kind='terminal' AND ended.resource_key=initial.resource_key AND ended.owner_type='principal' AND ended.owner_id=old.principal_id AND ended.authority_generation=p.authority_generation))) AND s.owner_agent_id IS NULL AND s.state='exited' AND p.state='exited')) OR EXISTS(SELECT 1 FROM processes WHERE process_id=?4 OR process_run_uuid=?5)",params![c.terminal_id.to_string(),c.preparation.mission_id.to_string(),c.preparation.purpose_key,c.process_id.to_string(),c.process_run_uuid.to_string()],|r|r.get(0))?;
    if exists {
        return Err(invalid(
            "registered terminal/process requires reconciliation before launch",
        ));
    }
    Ok(())
}
fn reserve_terminal_capacity_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    terminal: TerminalId,
    process_id: ProcessId,
    pools: &TerminalAuxiliaryPools,
) -> Result<[ReservationId; 3], StoreError> {
    let ids = [
        ReservationId::from_uuid(config.id_generator.new_uuid()),
        ReservationId::from_uuid(config.id_generator.new_uuid()),
        ReservationId::from_uuid(config.id_generator.new_uuid()),
    ];
    for ((pool, kind), id) in pool_bindings(pools).into_iter().zip(ids) {
        let (owner_type, owner_id) = if kind == "pty" {
            ("terminal", terminal.to_string())
        } else {
            ("process", process_id.to_string())
        };
        crate::budgets::tx_reserve_capacity(
            tx,
            daemon.authority_generation,
            daemon.daemon_epoch,
            now,
            &CapacityReservationRequest {
                reservation_id: id,
                pool_id: pool,
                execution_owner: None,
                owner_type: owner_type.to_owned(),
                owner_id,
                admission_class: None,
                amount: 1,
            },
        )?;
    }
    Ok(ids)
}
#[expect(
    clippy::too_many_arguments,
    reason = "Explicit identities and authenticated scope of one atomic preparation"
)]
pub(crate) fn prepare_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    terminal: TerminalId,
    receipt: ReceiptId,
    actor: &ActorId,
    project: Option<ProjectId>,
    prep: &TerminalAllocationPreparation,
    events: &mut Vec<EventAppendSpec>,
) -> Result<Revision, StoreError> {
    let canaries = take_ephemeral_arg_redaction_canaries(terminal);
    if daemon.mode != unleash_domain::DaemonMode::Ready
        || config
            .clock_uncertain
            .load(std::sync::atomic::Ordering::Acquire)
    {
        drop(canaries);
        return Err(invalid(
            "terminal preparation requires ready daemon and certain clock",
        ));
    }
    let TerminalAllocationScope::ProjectConfiguration { project_id, .. } = prep.scope;
    if project != Some(project_id) {
        return Err(invalid("terminal project differs from mission scope"));
    }
    let principal = principal(tx, actor)?;
    validate_preparation(tx, now, prep, actor, &principal)?;
    validate_pools(tx, &prep.auxiliary)?;
    let resource_key = available_property_key(tx, daemon, terminal, prep)?;
    now.as_i64()
        .checked_add(prep.lease_ttl_ms)
        .ok_or_else(|| invalid("terminal lease deadline overflow"))?;
    let action_id = ActionId::from_uuid(config.id_generator.new_uuid());
    let process_id = ProcessId::from_uuid(config.id_generator.new_uuid());
    let process_run_uuid = ProcessRunUuid::from_uuid(config.id_generator.new_uuid());
    let host_id = HostId::from_uuid(config.id_generator.new_uuid());
    let lease_id = LeaseId::from_uuid(config.id_generator.new_uuid());
    let lease = tx_acquire_lease(
        tx,
        &LeaseLineageCtx {
            authority: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            boot_identity: &daemon.boot_identity,
            now_ms: now,
        },
        lease_id,
        &crate::AcquireLeaseRequest {
            resource_kind: "terminal".to_owned(),
            resource_key,
            owner_type: "principal".to_owned(),
            owner_id: principal.to_string(),
            ttl_ms: prep.lease_ttl_ms,
        },
    )?;
    let [
        host_reservation_id,
        child_reservation_id,
        pty_reservation_id,
    ] = reserve_terminal_capacity_tx(
        tx,
        config,
        daemon,
        now,
        terminal,
        process_id,
        &prep.auxiliary,
    )?;
    let (policy_revision, security_policy_digest) = policy(tx, project_id)?;
    let mut persisted_prep = prep.clone();
    let canary_refs: Vec<&str> = canaries
        .iter()
        .map(arg_redaction::ZeroizedCanary::as_str)
        .collect();
    persisted_prep.process_spec.arguments =
        arg_redaction::redact_arguments_with_refs(&prep.process_spec.arguments, &canary_refs);
    drop(canaries);
    let context = TerminalAllocationContext {
        schema_version: 1,
        terminal_id: terminal,
        process_id,
        process_run_uuid,
        host_id,
        action_id,
        receipt_id: receipt,
        actor_id: actor.clone(),
        principal_id: principal,
        authority_generation: daemon.authority_generation,
        daemon_epoch: daemon.daemon_epoch,
        daemon_boot_identity: daemon.boot_identity.clone(),
        lease_id,
        resource_fence: lease.fence,
        lease_expires_at: lease.expires_at_ms,
        host_reservation_id,
        child_reservation_id,
        pty_reservation_id,
        preparation: persisted_prep,
        policy_revision,
        security_policy_digest,
    };
    let digest = canonical_sha256(&context)?;
    tx.pragma_update(None, "defer_foreign_keys", "ON")?;
    tx.execute("INSERT INTO terminal_allocations(terminal_id,receipt_id,action_id,process_id,process_run_uuid,principal_id,mission_id,project_id,purpose_key,lease_id,preparation_digest,context_digest,context_json,state,revision) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'allocated',1)",params![terminal.to_string(),receipt.to_string(),action_id.to_string(),process_id.to_string(),process_run_uuid.to_string(),context.principal_id.as_str(),prep.mission_id.to_string(),project_id.to_string(),prep.purpose_key,lease_id.to_string(),canonical_sha256(prep)?.to_string(),digest.to_string(),serde_json::to_string(&context)?])?;
    events.push(EventAppendSpec{event_type:"TerminalAcquired".to_owned(),aggregate_type:AggregateKind::TerminalAllocation,aggregate_id:terminal.as_uuid(),aggregate_revision:Revision::new(1),project_id:Some(project_id),correlation_id:terminal.as_uuid(),causation_kind:EventCausationKind::Command,causation_id:None,payload:json!({"terminal_id":terminal,"process_id":process_id,"process_run_uuid":process_run_uuid,"action_id":action_id,"lease_id":lease_id,"resource_fence":context.resource_fence,"context_digest":digest,"state":"preparing","reused":false,"discovery":{"candidates":[],"decision":"new","reason":"no_registered_resource"}}).as_object().cloned().ok_or_else(||invalid("invalid terminal event"))?,sensitivity:Sensitivity::Project,outbox_destinations:vec!["clients".to_owned(),"harness".to_owned()]});
    Ok(Revision::new(1))
}

struct AllocationSqlRow {
    json: String,
    digest: String,
    state: String,
    revision: i64,
    dispatch: Option<String>,
    action_state: Option<String>,
    retirement_evidence_id: Option<String>,
}

pub(crate) fn read_conn(
    conn: &Connection,
    terminal: TerminalId,
) -> Result<Option<TerminalAllocationRecord>, StoreError> {
    let row:Option<AllocationSqlRow>=conn.query_row("SELECT t.context_json,t.context_digest,t.state,t.revision,t.dispatch_id,a.state,t.retirement_evidence_id FROM terminal_allocations t LEFT JOIN actions a ON a.action_id=t.action_id WHERE t.terminal_id=?1",[terminal.to_string()],|r|Ok(AllocationSqlRow{json:r.get(0)?,digest:r.get(1)?,state:r.get(2)?,revision:r.get(3)?,dispatch:r.get(4)?,action_state:r.get(5)?,retirement_evidence_id:r.get(6)?})).optional()?;
    row.map(|row| {
        let context: TerminalAllocationContext = serde_json::from_str(&row.json)?;
        let context_digest: Sha256Digest = row.digest.parse()?;
        if context.schema_version != 1
            || context.terminal_id != terminal
            || canonical_sha256(&context)? != context_digest
        {
            return Err(invalid("terminal context integrity mismatch"));
        }
        Ok(TerminalAllocationRecord {
            retirement_evidence_id: row.retirement_evidence_id,
            context,
            context_digest,
            state: match row.state.as_str() {
                "allocated" => TerminalAllocationState::Allocated,
                "launch_resolved" => TerminalAllocationState::LaunchResolved,
                "retired" => TerminalAllocationState::Retired,
                _ => return Err(invalid("terminal allocation state invalid")),
            },
            revision: Revision::new(
                u64::try_from(row.revision).map_err(|_| invalid("terminal revision invalid"))?,
            ),
            dispatch_id: row.dispatch.map(|s| s.parse()).transpose()?,
            action_state: row
                .action_state
                .as_deref()
                .map(crate::recovery_ops::parse_action_state)
                .transpose()?,
        })
    })
    .transpose()
}
fn for_action(
    conn: &Connection,
    action: ActionId,
) -> Result<Option<TerminalAllocationRecord>, StoreError> {
    let terminal: Option<String> = conn
        .query_row(
            "SELECT terminal_id FROM terminal_allocations WHERE action_id=?1",
            [action.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    terminal
        .map(|s| read_conn(conn, s.parse()?))
        .transpose()
        .map(Option::flatten)
}
pub(crate) fn validate_incarnation(
    tx: &Transaction<'_>,
    d: &DaemonStateRow,
    action: ActionId,
) -> Result<(), StoreError> {
    terminal_input_writer::validate_incarnation(tx, d, action)?;
    if let Some(record) = control_read_conn(tx, action)? {
        let c = &record.context;
        if c.authority_generation != d.authority_generation {
            return Err(StoreError::StaleAuthorityGeneration {
                expected: d.authority_generation,
                actual: c.authority_generation,
                command_id: None,
            });
        }
        if c.daemon_epoch != d.daemon_epoch || c.daemon_boot_identity != d.boot_identity {
            return Err(stale("terminal control belongs to an old incarnation"));
        }
    }
    if let Some(record) = for_action(tx, action)? {
        let c = &record.context;
        if c.authority_generation != d.authority_generation {
            return Err(StoreError::StaleAuthorityGeneration {
                expected: d.authority_generation,
                actual: c.authority_generation,
                command_id: None,
            });
        }
        if c.daemon_epoch != d.daemon_epoch || c.daemon_boot_identity != d.boot_identity {
            return Err(stale("terminal preparation belongs to an old incarnation"));
        }
    }
    Ok(())
}
fn validate_lease(
    tx: &Transaction<'_>,
    d: &DaemonStateRow,
    now: TimestampMs,
    c: &TerminalAllocationContext,
) -> Result<(), StoreError> {
    let row:Option<(String,String,String,String,String,i64,i64,String,i64)>=tx.query_row("SELECT authority_generation,resource_kind,resource_key,owner_type,owner_id,daemon_epoch,fence,boot_identity,expires_at_ms FROM resource_leases WHERE lease_id=?1 AND state='held'",[c.lease_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?))).optional()?;
    let Some((auth, kind, resource, owner_type, owner, epoch, fence, boot, expiry)) = row else {
        return Err(stale("terminal resource lease is not held"));
    };
    if auth != d.authority_generation.to_string()
        || kind != "terminal"
        || resource != key(&c.preparation)?
        || owner_type != "principal"
        || owner != c.principal_id.as_str()
        || epoch != integer(d.daemon_epoch.as_u64())?
        || fence != integer(c.resource_fence.as_u64())?
        || boot != d.boot_identity
        || expiry <= now.as_i64()
        || c.lease_expires_at.as_i64() <= now.as_i64()
    {
        return Err(stale(
            "terminal resource lease target, incarnation, fence or TTL differs",
        ));
    }
    tx_validate_lease_fence(
        tx,
        d.authority_generation,
        d.daemon_epoch,
        &FenceAssertion {
            lease_id: c.lease_id,
            authority_generation: d.authority_generation,
            daemon_epoch: d.daemon_epoch,
            fence: c.resource_fence,
            owner_id: c.principal_id.to_string(),
        },
    )
}
fn validate_holds(tx: &Transaction<'_>, c: &TerminalAllocationContext) -> Result<(), StoreError> {
    validate_pools(tx, &c.preparation.auxiliary)?;
    for ((pool, kind), id) in pool_bindings(&c.preparation.auxiliary).into_iter().zip([
        c.host_reservation_id,
        c.child_reservation_id,
        c.pty_reservation_id,
    ]) {
        let (owner_type, owner) = if kind == "pty" {
            ("terminal", c.terminal_id.to_string())
        } else {
            ("process", c.process_id.to_string())
        };
        let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM capacity_reservations WHERE reservation_id=?1 AND pool_id=?2 AND owner_type=?3 AND owner_id=?4 AND amount=1 AND admission_class IS NULL AND state='held' AND authority_generation=?5 AND daemon_epoch=?6)",params![id.to_string(),pool.to_string(),owner_type,owner,c.authority_generation.to_string(),integer(c.daemon_epoch.as_u64())?],|r|r.get(0))?;
        if !valid {
            return Err(invalid("terminal auxiliary hold differs from preparation"));
        }
    }
    Ok(())
}
fn validate_live(
    tx: &Transaction<'_>,
    d: &DaemonStateRow,
    now: TimestampMs,
    r: &TerminalAllocationRecord,
) -> Result<(), StoreError> {
    let c = &r.context;
    validate_incarnation(tx, d, c.action_id)?;
    if r.state == TerminalAllocationState::Retired {
        return Err(invalid(
            "terminal allocation has a qualified disposition; old generation cannot relaunch",
        ));
    }
    ensure_no_registered_resource(tx, c)?;
    if d.mode != unleash_domain::DaemonMode::Ready {
        return Err(invalid("terminal launch requires ready daemon"));
    }
    if principal(tx, &c.actor_id)? != c.principal_id {
        return Err(invalid("terminal principal changed"));
    }
    validate_preparation(tx, now, &c.preparation, &c.actor_id, &c.principal_id)?;
    validate_lease(tx, d, now, c)?;
    validate_holds(tx, c)?;
    let TerminalAllocationScope::ProjectConfiguration { project_id, .. } = c.preparation.scope;
    if policy(tx, project_id)? != (c.policy_revision, c.security_policy_digest) {
        return Err(invalid("terminal security policy changed"));
    }
    let receipt:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM command_receipts WHERE receipt_id=?1 AND actor_id=?2 AND aggregate_id=?3 AND command_type='AcquireTerminal' AND authority_generation=?4 AND state='accepted' AND response_state='full')",params![c.receipt_id.to_string(),c.actor_id.as_str(),c.terminal_id.to_string(),d.authority_generation.to_string()],|r|r.get(0))?;
    if !receipt {
        return Err(invalid(
            "terminal receipt is not attributable to the preparation",
        ));
    }
    Ok(())
}
pub(crate) fn validate_intent(
    tx: &Transaction<'_>,
    d: &DaemonStateRow,
    now: TimestampMs,
    intent: &BrokerIntent,
) -> Result<(), StoreError> {
    if terminal_release::validate_intent(tx, d, now, intent)? {
        return Ok(());
    }
    if terminal_renewal::validate_intent(tx, d, now, intent)? {
        return Ok(());
    }
    terminal_input_writer::validate_intent(tx, d, now, intent)?;
    if let Some(record) = control_read_conn(tx, intent.action_id)? {
        let c = &record.context;
        validate_control_live(tx, d, now, &record)?;
        if !matches!(
            record.state,
            TerminalControlState::Prepared | TerminalControlState::HandshakeResolved
        ) || intent.principal_id != c.principal_id
            || intent.cause
                != (BrokerCause::CommandReceipt {
                    receipt_id: c.receipt_id,
                })
            || intent.project_id != Some(c.project_id)
            || intent.scope_revision != c.scope_revision
            || intent.policy_revision != c.policy_revision
            || intent.payload_digest != record.context_digest
            || intent.action_deadline != c.expires_at_ms
            || intent.manifest.get("verb") != Some(&json!(TERMINAL_CONTROL_VERB))
            || intent.manifest.get("effects_class") != Some(&json!("process_exec"))
            || intent.manifest.get("resource_refs")
                != Some(&json!([{"kind":"terminal","value":c.terminal_id}]))
            || intent.manifest.get("secret_refs") != Some(&json!([]))
            || intent.manifest.get("provenance") != Some(&json!({"origin":"engine_internal"}))
        {
            return Err(invalid(
                "terminal control intent differs from accepted request",
            ));
        }
        return Ok(());
    }
    let record = for_action(tx, intent.action_id)?;
    let receipt_type: Option<String> =
        if let BrokerCause::CommandReceipt { receipt_id } = intent.cause {
            tx.query_row(
                "SELECT command_type FROM command_receipts WHERE receipt_id=?1",
                [receipt_id.to_string()],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };
    if record.is_none()
        && receipt_type.as_deref() != Some("AcquireTerminal")
        && intent.manifest.get("verb") != Some(&json!(TERMINAL_ALLOCATION_VERB))
        && intent.manifest.get("verb") != Some(&json!(TERMINAL_CONTROL_VERB))
    {
        return Ok(());
    }
    let r = record.ok_or_else(|| invalid("terminal allocation preparation missing"))?;
    let c = &r.context;
    validate_live(tx, d, now, &r)?;
    let TerminalAllocationScope::ProjectConfiguration {
        project_id,
        revision,
    } = c.preparation.scope;
    if intent.principal_id != c.principal_id
        || intent.cause
            != (BrokerCause::CommandReceipt {
                receipt_id: c.receipt_id,
            })
        || intent.project_id != Some(project_id)
        || intent.scope_revision != revision
        || intent.policy_revision != c.policy_revision
        || intent.payload_digest != r.payload_digest()
        || intent.action_deadline != c.lease_expires_at
        || intent.manifest.get("verb") != Some(&json!(TERMINAL_ALLOCATION_VERB))
        || intent.manifest.get("effects_class") != Some(&json!("process_exec"))
        || intent.manifest.get("resource_refs") != Some(&r.resource_refs())
        || intent.manifest.get("secret_refs") != Some(&json!([]))
        || intent.manifest.get("provenance") != Some(&json!({"origin":"engine_internal"}))
    {
        return Err(invalid(
            "terminal intent differs from authenticated allocation",
        ));
    }
    Ok(())
}
/// Motif refusé quand un refus certain est présenté pour un permis à usage unique déjà consommé.
const CONSUMED_PERMIT: &str = "terminal certain refusal requires an unconsumed permit";

/// Décision d'une garde d'intention de terminal pour une observation (REQ-TERM-003).
///
/// Une issue inconnue est admise sans preuve. Un refus certain ne l'est que si le permis à usage
/// unique de l'intention n'est pas consommé : il ne porte que sur une intention intacte et ne la
/// modifie pas. Tout autre état exige la preuve OS qualifiée de la phase.
pub(crate) fn unproven_observation(
    state: ActionState,
    permit_consumed: bool,
    proven: bool,
    unqualified: &'static str,
) -> Result<(), StoreError> {
    match state {
        ActionState::OutcomeUnknown => Ok(()),
        ActionState::ObservedFailure if !permit_consumed => Ok(()),
        ActionState::ObservedFailure => Err(invalid(CONSUMED_PERMIT)),
        _ if proven => Ok(()),
        _ => Err(invalid(unqualified)),
    }
}

/// Vrai quand la preuve OS qualifiée correspond exactement à cette phase d'observation.
fn proves_phase(phase: &crate::BrokerPhase, proof: Option<&TerminalObservationProof>) -> bool {
    proof.is_some_and(|p| canonical_sha256(phase).is_ok_and(|digest| p.phase_digest == digest))
}

pub(crate) fn guard_observation(
    tx: &Transaction<'_>,
    phase: &crate::BrokerPhase,
    proof: Option<&TerminalObservationProof>,
) -> Result<(), StoreError> {
    terminal_release_observation::guard_observation(tx, phase, proof)?;
    terminal_renewal_observation::guard_observation(tx, phase, proof)?;
    terminal_input_writer::guard_observation(tx, phase, proof)?;
    if let crate::BrokerPhase::Observation {
        action_id, receipt, ..
    } = phase
        && let Some(record) = control_read_conn(tx, *action_id)?
    {
        if receipt.state == ActionState::OutcomeUnknown {
            if record.state == TerminalControlState::HandshakeResolved {
                if record.dispatch_id != Some(receipt.dispatch_id) {
                    return Err(invalid("unknown terminal control dispatch differs"));
                }
                tx.execute("UPDATE terminal_control_intents SET state='outcome_unknown',revision=revision+1 WHERE action_id=?1 AND state='handshake_resolved' AND dispatch_id=?2",params![action_id.to_string(),receipt.dispatch_id.to_string()])?;
            }
        } else {
            unproven_observation(
                receipt.state,
                record.dispatch_id.is_some(),
                proves_phase(phase, proof),
                "terminal control observation producer not qualified",
            )?;
        }
    }
    if let crate::BrokerPhase::Observation {
        action_id, receipt, ..
    } = phase
        && let Some(record) = for_action(tx, *action_id)?
    {
        unproven_observation(
            receipt.state,
            record.dispatch_id.is_some(),
            proves_phase(phase, proof),
            "terminal OS observation producer not qualified",
        )?;
    }
    Ok(())
}

/// Exact non-secret facts captured from the live, authenticated host by the daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalLaunchObservation {
    /// Planned terminal identity.
    pub terminal_id: TerminalId,
    /// Exact action.
    pub action_id: ActionId,
    /// Unique durable dispatch.
    pub dispatch_id: DispatchId,
    /// Immutable preparation.
    pub context_digest: Sha256Digest,
    /// Planned host acknowledged by the real host.
    pub host_id: HostId,
    /// Physical process identity, never an adopted PID.
    pub process_run_uuid: ProcessRunUuid,
    /// Actual OS PID.
    pub pid: u32,
    /// Actual OS PGID.
    pub pgid: u32,
    /// Actual owner UID.
    pub owner_uid: u32,
    /// Actual boot identity.
    pub boot_identity: String,
    /// Actual start identity.
    pub start_identity: String,
    /// Qualified identity backend.
    pub identity_backend: String,
    /// Digest of the protected host manifest actually inspected.
    pub manifest_digest: Sha256Digest,
    /// Effective environment attested by the host.
    pub effective_environment_digest: Sha256Digest,
    /// Last durable output watermark.
    pub durable_log_seq: u64,
    /// Native facts captured with this observation. Older objects omit the field
    /// and preserve their original digest; absence is never inferred as zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_state: Option<terminal_acquisition_query::TerminalObservedInputState>,
    /// Time the authenticated host facts were captured, before proof publication.
    pub observed_at_ms: TimestampMs,
    /// Exit code, only when observed.
    pub exit_code: Option<i32>,
    /// Exit signal, only when observed.
    pub exit_signal: Option<i32>,
    /// Whether completion has been observed by the owning host.
    pub exited: bool,
}

pub(crate) struct TerminalObservationProof {
    phase_digest: Sha256Digest,
    pub(crate) resize_result: Option<terminal_renewal_types::TerminalResizeResult>,
}

impl crate::UnleashStore {
    /// Commit actual process/PTY facts and the exact broker observation atomically.
    /// # Errors
    /// Refuses unbound observations, another incarnation, missing published evidence or replay divergence.
    pub fn commit_terminal_launch_observation(
        &self,
        observation: TerminalLaunchObservation,
        phase: crate::BrokerPhaseRequest,
    ) -> Result<crate::BrokerPhaseCommit, StoreError> {
        let cfg = self.config().clone();
        let committed=self.execute_in_writer_tx(crate::WriteCriticality::Normal,move|tx,now| {
            let d=read_daemon_state_conn(tx)?;
            let r=read_conn(tx,observation.terminal_id)?.ok_or_else(||invalid("terminal observation has no allocation"))?;
            let c=&r.context;
            let digest=canonical_sha256(&observation)?;
            if observation.input_state.as_ref().is_some_and(|state|
                state.last_confirmed_input_seq != 0 || !state.unknown_input_seqs.is_empty()) {
                return Err(invalid("new terminal input state differs from its native initial observation"));
            }
            let crate::BrokerPhase::Observation {action_id,receipt,..}=&phase.phase else {return Err(invalid("terminal observation requires observation phase"));};
            if *action_id!=c.action_id || observation.action_id!=c.action_id || observation.host_id!=c.host_id
                || observation.process_run_uuid!=c.process_run_uuid || observation.context_digest!=r.context_digest
                || r.dispatch_id!=Some(observation.dispatch_id) || receipt.dispatch_id!=observation.dispatch_id
                || receipt.output_digest!=Some(digest) || receipt.state!=ActionState::ObservedSuccess
                || observation.owner_uid!=d.owner_uid
                || observation.pid==0 || observation.pgid==0 || observation.boot_identity!=d.boot_identity
                || observation.start_identity.trim().is_empty() || !["macos_proc_pidinfo","linux_procfs"].contains(&observation.identity_backend.as_str())
                || (!observation.exited && (observation.exit_code.is_some() || observation.exit_signal.is_some()))
                || (observation.exit_code.is_some() && observation.exit_signal.is_some()) {
                return Err(invalid("terminal observation differs from its actual allocation"));
            }
            let existing:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM processes WHERE process_id=?1)",[c.process_id.to_string()],|row|row.get(0))?;
            if existing {return crate::broker_writer::commit_phase_tx(tx,&cfg,now,&phase);}
            validate_incarnation(tx,&d,c.action_id)?;
            validate_lease(tx,&d,now,c)?;
            validate_holds(tx,c)?;
            crate::broker_writer::validate_execution_dispatch_tx(tx,&d,now,c.action_id,observation.dispatch_id)?;
            let started_at_ms:i64=tx.query_row("SELECT started_at_ms FROM action_dispatches WHERE dispatch_id=?1 AND action_id=?2",params![observation.dispatch_id.to_string(),c.action_id.to_string()],|row|row.get(0))?;
            // Facts are captured before publication/fsync; the broker receipt is
            // created only after the executor returns. Preserve both times.
            // The generic broker writer also checks receipt <= writer_now.
            if observation.observed_at_ms.as_i64()<started_at_ms || observation.observed_at_ms>receipt.observed_at_ms {
                return Err(invalid("terminal capture timestamp is outside dispatch and receipt"));
            }
            let evidence:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM object_references f JOIN object_records o ON o.object_hash=f.object_hash WHERE f.owner_kind='terminal_launch_observation' AND f.owner_id=?1 AND f.source_field=?2 AND f.object_hash=?3 AND f.state='live' AND o.state='live')",params![c.terminal_id.to_string(),observation.dispatch_id.to_string(),digest.to_string()],|row|row.get(0))?;
            if !evidence {return Err(invalid("actual terminal observation object is not published"));}
            let process_state=if observation.exited {"exited"}else{"live"};
            let terminal_state=if observation.exited {"exited"}else{"ready"};
            tx.execute("INSERT INTO processes(process_id,action_id,process_run_uuid,authority_generation,host_id,pid,pgid,boot_identity,start_identity,identity_backend,owner_uid,cwd_ref,worktree_id,state,last_observed_at_ms,exit_code,exit_signal) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,NULL,?13,?14,?15,?16)",params![c.process_id.to_string(),c.action_id.to_string(),c.process_run_uuid.to_string(),c.authority_generation.to_string(),c.host_id.to_string(),observation.pid,observation.pgid,observation.boot_identity,observation.start_identity,observation.identity_backend,observation.owner_uid,c.preparation.process_spec.cwd_canonical,process_state,observation.observed_at_ms.as_i64(),observation.exit_code,observation.exit_signal])?;
            tx.execute("INSERT INTO terminal_sessions(terminal_id,process_id,owner_agent_id,mission_id,purpose_key,rows,cols,lease_id,input_seq,durable_log_seq,state) VALUES(?1,?2,NULL,?3,?4,?5,?6,?7,0,?8,?9)",params![c.terminal_id.to_string(),c.process_id.to_string(),c.preparation.mission_id.to_string(),c.preparation.purpose_key,c.preparation.process_spec.rows,c.preparation.process_spec.cols,c.lease_id.to_string(),integer(observation.durable_log_seq)?,terminal_state])?;
            let proof=TerminalObservationProof {phase_digest:canonical_sha256(&phase.phase)?,resize_result:None};
            crate::broker_writer::commit_terminal_observation_tx(tx,&cfg,now,&phase,&proof)
        })?;
        if !committed.replayed {
            self.config()
                .cutpoints
                .hit(crate::StoreCutpoint::C2AfterCommandCommit)?;
        }
        Ok(committed)
    }
}
pub(crate) fn resolve_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &ResolveTerminalLaunchRequest,
) -> Result<ResolvedTerminalLaunch, StoreError> {
    let d = read_daemon_state_conn(tx)?;
    if request.authority_generation != d.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: d.authority_generation,
            actual: request.authority_generation,
            command_id: None,
        });
    }
    if config
        .clock_uncertain
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(invalid("terminal lease clock uncertain"));
    }
    require_security_admin(&request.caller, "AcquireTerminal")?;
    let record = read_conn(tx, request.terminal_id)?
        .ok_or_else(|| invalid("terminal preparation absent"))?;
    let c = &record.context;
    if record.state != TerminalAllocationState::Allocated || record.dispatch_id.is_some() {
        return Err(invalid(
            "terminal launch already resolved; inspection and reconciliation required",
        ));
    }
    if record.revision != request.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: record.revision,
            expected_revision: request.expected_revision,
            command_id: None,
        });
    }
    if request.caller.actor_id != c.actor_id
        || request.action_id != c.action_id
        || request.process_run_uuid != c.process_run_uuid
        || request.context_digest != record.context_digest
        || request.payload_digest != record.payload_digest()
    {
        return Err(invalid("terminal resolution differs from preparation"));
    }
    validate_live(tx, &d, now, &record)?;
    if request.lease.lease_id != c.lease_id
        || request.lease.owner_id != c.principal_id.as_str()
        || request.lease.authority_generation != c.authority_generation
        || request.lease.daemon_epoch != c.daemon_epoch
        || request.lease.fence != c.resource_fence
    {
        return Err(stale("terminal resolution resource assertion differs"));
    }
    crate::broker_writer::validate_execution_dispatch_tx(
        tx,
        &d,
        now,
        c.action_id,
        request.dispatch_id,
    )?;
    let changed=tx.execute("UPDATE terminal_allocations SET state='launch_resolved',revision=revision+1,dispatch_id=?2,resolved_at_ms=?3 WHERE terminal_id=?1 AND state='allocated' AND revision=?4 AND dispatch_id IS NULL",params![c.terminal_id.to_string(),request.dispatch_id.to_string(),now.as_i64(),integer(request.expected_revision.as_u64())?])?;
    if changed != 1 {
        return Err(invalid("terminal allocation resolution race"));
    }
    append_resolution_event(tx, config, &d, now, c, request.dispatch_id)?;
    config
        .cutpoints
        .hit(crate::StoreCutpoint::C1BeforeCommandCommit)?;
    Ok(ResolvedTerminalLaunch {
        allocation: read_conn(tx, c.terminal_id)?
            .ok_or_else(|| invalid("terminal preparation disappeared"))?,
    })
}
fn append_resolution_event(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    d: &DaemonStateRow,
    now: TimestampMs,
    c: &TerminalAllocationContext,
    dispatch: DispatchId,
) -> Result<(), StoreError> {
    let event = config.id_generator.new_uuid().to_string();
    let TerminalAllocationScope::ProjectConfiguration { project_id, .. } = c.preparation.scope;
    let payload = json!({"terminal_id":c.terminal_id,"process_id":c.process_id,"process_run_uuid":c.process_run_uuid,"action_id":c.action_id,"dispatch_id":dispatch,"lease_id":c.lease_id,"resource_fence":c.resource_fence,"state":"preparing","os_observation":null});
    tx.execute("INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,event_ordinal,event_type,schema_version,project_id,actor_ref,actor_id,occurred_at_ms,recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,causation_kind,causation_id,causation_receipt_id,correlation_id) VALUES(?1,?2,'terminal_allocation',?3,2,0,'ProcessLaunchPrepared',1,?4,?5,?5,?6,?6,?7,'full',?8,'restricted','command',?9,?9,?3)",params![event,d.stream_id.to_string(),c.terminal_id.to_string(),project_id.to_string(),c.actor_id.as_str(),now.as_i64(),serde_json::to_string(&payload)?,canonical_sha256(&payload)?.to_string(),c.receipt_id.to_string()])?;
    tx.execute("INSERT INTO outbox(event_id,destination,state,delivery_attempt,next_attempt_at_ms,authority_generation,consumer_version,delivery_key,rearm_count) VALUES(?1,'clients','pending',0,?2,?3,?4,?5,0)",params![event,now.as_i64(),d.authority_generation.to_string(),config.consumer_version,format!("{event}:clients")])?;
    Ok(())
}

/// Bounded `SQLite` projection for the daemon snapshot, without host contact or lease renewal.
mod metadata_projection {
    use crate::StoreError;
    use serde::Serialize;
    use std::collections::HashSet;
    use unleash_domain::{ActorId, ProcessRunUuid, ProjectId, Revision, TerminalId};

    const PAGE_LIMIT: usize = 256;

    /// Bounded terminal-control metadata in the caller snapshot, without capabilities.
    #[derive(Serialize)]
    pub struct TerminalMetadataPage {
        /// Actor/project-filtered generations eligible for inspection.
        pub items: Vec<TerminalMetadata>,
        /// More eligible generations existed beyond the bound.
        pub truncated: bool,
    }

    /// One registered generation; no usable lease ID, capability or fence is exposed.
    #[derive(Serialize)]
    pub struct TerminalMetadata {
        terminal_id: TerminalId,
        process_run_uuid: ProcessRunUuid,
        project_id: ProjectId,
        control_revision: Revision,
        terminal_state: String,
        process_state: String,
        lease_state: String,
        control_state: Option<String>,
    }

    impl TerminalMetadata {
        pub(crate) fn allows_control_result(
            &self,
            terminal: TerminalId,
            run: ProcessRunUuid,
        ) -> bool {
            self.terminal_id == terminal
                && self.process_run_uuid == run
                && self.process_state == "live"
                && ["ready", "busy", "detached"].contains(&self.terminal_state.as_str())
                && self.lease_state == "held"
                && self.control_state.is_none()
        }
    }

    /// Project persisted control facts within the caller existing read transaction.
    /// # Errors
    /// Rejects malformed identities, context digests, watermarks or pending dispatch bindings.
    pub fn read_terminal_metadata<S: std::hash::BuildHasher>(
        conn: &rusqlite::Connection,
        actor: &ActorId,
        project_filter: Option<ProjectId>,
        allowed_projects: Option<&HashSet<ProjectId, S>>,
    ) -> Result<TerminalMetadataPage, StoreError> {
        let allowed = allowed_projects
            .map(|projects| {
                serde_json::to_string(&projects.iter().map(ToString::to_string).collect::<Vec<_>>())
            })
            .transpose()?;
        let project = project_filter.map(|project| project.to_string());
        // Filtering precedes LIMIT so neither rows nor the truncation bit disclose
        // another actor/project. All values are bound parameters, never SQL text.
        let released = " OR (l.state='released' AND s.state='detached' AND EXISTS(SELECT 1 FROM terminal_release_intents r JOIN actions effect ON effect.action_id=r.action_id JOIN object_records o ON o.object_hash=r.observation_object_hash JOIN object_references f ON f.object_hash=o.object_hash WHERE r.terminal_id=s.terminal_id AND r.lease_id=l.lease_id AND r.state='observed' AND r.control_revision+1=s.control_revision AND r.actor_id=owner.actor_id AND r.principal_id=a.principal_id AND r.authority_generation=d.authority_generation AND json_extract(r.context_json,'$.daemon_boot_identity')=d.boot_identity AND json_extract(r.context_json,'$.initial_action_id')=a.action_id AND json_extract(r.context_json,'$.initial_context_digest')=a.context_digest AND json_extract(r.context_json,'$.process_run_uuid')=p.process_run_uuid AND effect.state='observed_success' AND effect.action_type='terminal.release' AND effect.payload_hash=r.context_digest AND o.state='live' AND f.owner_kind='terminal_release_observation' AND f.owner_id=r.action_id AND f.source_field=r.dispatch_id AND f.state='live')) OR (l.state='released' AND EXISTS(SELECT 1 FROM terminal_release_intents r JOIN actions effect ON effect.action_id=r.action_id JOIN object_records o ON o.object_hash=r.observation_object_hash JOIN object_references f ON f.object_hash=o.object_hash JOIN events de ON de.event_id=r.disposition_event_id WHERE r.terminal_id=s.terminal_id AND r.lease_id=l.lease_id AND r.state='disposed' AND r.control_revision+1=s.control_revision AND r.actor_id=owner.actor_id AND r.principal_id=a.principal_id AND r.authority_generation=d.authority_generation AND json_extract(r.context_json,'$.daemon_boot_identity')=d.boot_identity AND json_extract(r.context_json,'$.initial_action_id')=a.action_id AND json_extract(r.context_json,'$.initial_context_digest')=a.context_digest AND json_extract(r.context_json,'$.process_run_uuid')=p.process_run_uuid AND effect.state='observed_success' AND effect.action_type='terminal.release' AND effect.payload_hash=r.context_digest AND o.state='live' AND f.owner_kind='action' AND f.owner_id=r.action_id AND f.source_field='terminal_release_history:'||r.dispatch_id AND f.state='live' AND de.event_type='TerminalReleaseDispositionRecorded' AND de.aggregate_type='terminal_control' AND de.aggregate_id=s.terminal_id AND de.aggregate_revision=s.control_revision))";
        let mut statement=conn.prepare(&format!("SELECT s.terminal_id,p.process_run_uuid,a.project_id,s.control_revision,s.state,p.state,l.state,control.action_id
        FROM terminal_sessions s
        JOIN processes p ON p.process_id=s.process_id
        JOIN terminal_allocations a ON a.terminal_id=s.terminal_id AND a.process_id=p.process_id AND a.process_run_uuid=p.process_run_uuid AND a.action_id=p.action_id
        JOIN actions launch ON launch.action_id=a.action_id AND launch.origin_kind='control_plane' AND launch.control_principal_id=a.principal_id AND launch.action_type='terminal.acquire' AND launch.state='observed_success' AND launch.authority_generation=json_extract(a.context_json,'$.authority_generation') AND launch.payload_hash=a.context_digest
        JOIN principals owner ON owner.principal_id=a.principal_id
        JOIN resource_leases l ON l.lease_id=s.lease_id
        JOIN resource_leases initial_lease ON initial_lease.lease_id=a.lease_id AND initial_lease.resource_kind='terminal'
        JOIN daemon_state d ON d.singleton=1
        LEFT JOIN terminal_control_intents control ON control.terminal_id=s.terminal_id AND control.previous_lease_id=s.lease_id AND control.authority_generation=d.authority_generation AND control.actor_id=owner.actor_id AND control.principal_id=a.principal_id AND json_extract(control.context_json,'$.initial_action_id')=a.action_id AND json_extract(control.context_json,'$.initial_context_digest')=a.context_digest AND json_extract(control.context_json,'$.previous_control_revision')=s.control_revision AND control.state IN ('prepared','handshake_resolved','outcome_unknown')
        LEFT JOIN broker_dispatches transfer ON transfer.action_id=control.action_id AND (control.dispatch_id IS NULL OR transfer.dispatch_id=control.dispatch_id) AND transfer.authority_generation=control.authority_generation AND transfer.daemon_epoch=control.daemon_epoch
        LEFT JOIN resource_leases pending_lease ON pending_lease.lease_id=control.next_lease_id AND pending_lease.authority_generation=d.authority_generation AND pending_lease.boot_identity=d.boot_identity AND pending_lease.resource_kind='terminal' AND pending_lease.resource_key=initial_lease.resource_key AND pending_lease.owner_type='principal' AND pending_lease.owner_id=a.principal_id AND pending_lease.daemon_epoch=control.daemon_epoch AND pending_lease.fence=control.next_fence AND pending_lease.state IN ('reconciling','suspect')
        JOIN capacity_reservations cap ON cap.reservation_id=json_extract(a.context_json,'$.pty_reservation_id') AND cap.owner_type='terminal' AND cap.owner_id=s.terminal_id AND cap.amount=1
        JOIN capacity_pools pool ON pool.pool_id=cap.pool_id AND pool.pool_id=?4 AND pool.pool_kind='pty' AND pool.scope_key='global' AND pool.hard_limit<=50
        WHERE p.authority_generation=d.authority_generation AND p.boot_identity=d.boot_identity AND p.owner_uid=d.owner_uid
        AND p.pid>0 AND p.pgid>0 AND length(trim(p.start_identity))>0 AND p.identity_backend IN ('macos_proc_pidinfo','linux_procfs')
        AND l.authority_generation=d.authority_generation AND l.boot_identity=d.boot_identity AND l.resource_kind='terminal' AND l.resource_key=initial_lease.resource_key
        AND l.owner_type='principal' AND l.owner_id=a.principal_id AND (l.state IN ('held','suspect','reconciling') OR (l.state='revoked' AND control.state IN ('handshake_resolved','outcome_unknown') AND transfer.dispatch_id IS NOT NULL AND pending_lease.lease_id IS NOT NULL){released})
        AND p.state IN ('live','suspect') AND s.state IN ('ready','busy','detached','suspect')
        AND cap.authority_generation=d.authority_generation AND cap.state IN ('held','reconciling')
        AND owner.actor_id=?1 AND owner.principal_kind='user' AND owner.state='active' AND json_extract(a.context_json,'$.actor_id')=?1
        AND (?2 IS NULL OR a.project_id=?2) AND (?3 IS NULL OR a.project_id IN (SELECT value FROM json_each(?3)))
        ORDER BY s.terminal_id LIMIT 257"))?;
        let rows = statement.query_map(
            rusqlite::params![
                actor.as_str(),
                project,
                allowed,
                super::TERMINAL_PTY_POOL_ID.to_string()
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            },
        )?;
        let mut items = Vec::new();
        for row in rows {
            let (
                terminal,
                run,
                project,
                revision,
                terminal_state,
                process_state,
                lease_state,
                control_action,
            ) = row?;
            let invalid = || {
                StoreError::InvariantViolation(
                    "invalid terminal metadata identity or revision".into(),
                )
            };
            items.push(TerminalMetadata {
                terminal_id: terminal.parse().map_err(|_| invalid())?,
                process_run_uuid: run.parse().map_err(|_| invalid())?,
                project_id: project.parse().map_err(|_| invalid())?,
                control_revision: Revision::new(u64::try_from(revision).map_err(|_| invalid())?),
                terminal_state,
                process_state,
                lease_state,
                control_state: pending_state(conn, control_action)?,
            });
        }
        let truncated = items.len() > PAGE_LIMIT;
        items.truncate(PAGE_LIMIT);
        Ok(TerminalMetadataPage { items, truncated })
    }

    fn pending_state(
        conn: &rusqlite::Connection,
        action: Option<String>,
    ) -> Result<Option<String>, StoreError> {
        let Some(action) = action else {
            return Ok(None);
        };
        let record = super::control_read_conn(conn, action.parse()?)?.ok_or_else(|| {
            StoreError::InvariantViolation("terminal control projection has no intention".into())
        })?;
        let Some(dispatch) = record.broker_dispatch_id else {
            if record.state != super::TerminalControlState::Prepared || record.dispatch_id.is_some()
            {
                return Err(StoreError::InvariantViolation(
                    "terminal control projection has no broker dispatch".into(),
                ));
            }
            return Ok(Some("prepared".into()));
        };
        let c = &record.context;
        let attributable:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM action_dispatches marker JOIN broker_dispatches binding ON binding.dispatch_id=marker.dispatch_id JOIN actions action ON action.action_id=marker.action_id WHERE marker.dispatch_id=?1 AND marker.action_id=?2 AND binding.action_id=?2 AND binding.authority_generation=?3 AND binding.daemon_epoch=?4 AND action.action_type='terminal.acquire_registered' AND action.payload_hash=?5 AND action.control_principal_id=?6 AND (SELECT COUNT(*) FROM action_dispatches WHERE action_id=?2)=1)",rusqlite::params![dispatch.to_string(),c.action_id.to_string(),c.authority_generation.to_string(),i64::try_from(c.daemon_epoch.as_u64()).map_err(|_|StoreError::InvariantViolation("terminal control epoch invalid".into()))?,record.context_digest.to_string(),c.principal_id.as_str()],|row|row.get(0))?;
        if !attributable || record.dispatch_id.is_some_and(|id| id != dispatch) {
            return Err(StoreError::InvariantViolation(
                "terminal control broker marker differs".into(),
            ));
        }
        if record.broker_action_state == Some(unleash_domain::ActionState::OutcomeUnknown) {
            return Ok(Some("outcome_unknown".into()));
        }
        let state = match record.state {
            super::TerminalControlState::Prepared => "dispatch_committed",
            super::TerminalControlState::HandshakeResolved => "handshake_resolved",
            super::TerminalControlState::OutcomeUnknown => {
                return Err(StoreError::InvariantViolation(
                    "terminal unknown differs from broker state".into(),
                ));
            }
            _ => {
                return Err(StoreError::InvariantViolation(
                    "terminal pending projection state invalid".into(),
                ));
            }
        };
        Ok(Some(state.into()))
    }
}

pub use metadata_projection::{TerminalMetadata, TerminalMetadataPage, read_terminal_metadata};

mod arg_redaction {
    use std::collections::VecDeque;
    use std::sync::{Mutex, OnceLock};
    use unleash_domain::TerminalId;

    const REDACTED: &str = "[REDACTED]";
    const MAX_EPHEMERAL_CANARY_SETS: usize = 64;

    pub(super) struct ZeroizedCanary(Vec<u8>);

    impl ZeroizedCanary {
        fn from_string(s: String) -> Self {
            Self(s.into_bytes())
        }

        pub(super) fn as_str(&self) -> &str {
            std::str::from_utf8(&self.0).unwrap_or("")
        }
    }

    impl Drop for ZeroizedCanary {
        fn drop(&mut self) {
            self.0.fill(0);
            std::hint::black_box(self.0.as_slice());
            self.0.clear();
        }
    }

    static EPHEMERAL_ARG_CANARIES: OnceLock<Mutex<VecDeque<(TerminalId, Vec<ZeroizedCanary>)>>> =
        OnceLock::new();

    fn canary_registry() -> &'static Mutex<VecDeque<(TerminalId, Vec<ZeroizedCanary>)>> {
        EPHEMERAL_ARG_CANARIES.get_or_init(|| Mutex::new(VecDeque::new()))
    }

    pub(super) fn register_ephemeral(terminal_id: TerminalId, canaries: Vec<String>) {
        let wrapped: Vec<ZeroizedCanary> = canaries
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(ZeroizedCanary::from_string)
            .collect();
        if wrapped.is_empty() {
            return;
        }
        let mut guard = canary_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|(id, _)| *id != terminal_id);
        while guard.len() >= MAX_EPHEMERAL_CANARY_SETS {
            let _ = guard.pop_front();
        }
        guard.push_back((terminal_id, wrapped));
    }

    pub(super) fn take_ephemeral(terminal_id: TerminalId) -> Vec<ZeroizedCanary> {
        let mut guard = canary_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pos) = guard.iter().position(|(id, _)| *id == terminal_id)
            && let Some((_, canaries)) = guard.remove(pos)
        {
            return canaries;
        }
        Vec::new()
    }

    fn push_secret(secrets: &mut Option<&mut Vec<String>>, val: &str) {
        if let Some(vec) = secrets.as_deref_mut() {
            let trimmed = val.trim();
            if trimmed.len() >= 4 && trimmed != REDACTED && !trimmed.contains(REDACTED) {
                vec.push(trimmed.to_owned());
            }
        }
    }

    pub(super) fn redact_arguments_with_refs(
        arguments: &[String],
        canaries: &[&str],
    ) -> Vec<String> {
        scan_or_redact_arguments_with_refs(arguments, canaries, None)
    }

    pub(super) fn extract_sensitive_cli_values(arguments: &[String]) -> Vec<String> {
        let mut collected = Vec::new();
        let _ = scan_or_redact_arguments_with_refs(arguments, &[], Some(&mut collected));
        collected.sort();
        collected.dedup();
        collected
    }

    pub(super) fn extract_sensitive_env_values<'a>(
        variables: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Vec<String> {
        let mut collected = Vec::new();
        for (k, v) in variables {
            let trimmed = v.trim();
            if trimmed.len() < 4 {
                continue;
            }
            if is_sensitive_kv_key(k) {
                collected.push(trimmed.to_owned());
            } else {
                let mut per_val = Some(&mut collected);
                let _ = redact_single_arg(v, &[], None, &mut per_val);
            }
        }
        collected.sort();
        collected.dedup();
        collected
    }

    const PASSWORD_SHORT_P_COMMANDS: &[&str] = &[
        "mysql",
        "mariadb",
        "mysqldump",
        "mysqladmin",
        "sshpass",
        "redis-cli",
        "mongo",
        "mongosh",
        "7z",
        "7za",
        "zip",
        "unzip",
        "sqlcmd",
    ];

    const BENIGN_SHORT_P_COMMANDS: &[&str] = &[
        "mkdir",
        "rmdir",
        "cp",
        "mv",
        "install",
        "ln",
        "tar",
        "rsync",
        "cargo",
        "npm",
        "npx",
        "yarn",
        "pnpm",
        "bun",
        "pip",
        "pip3",
        "uv",
        "pytest",
        "poetry",
        "git",
        "hg",
        "diff",
        "patch",
        "ps",
        "pgrep",
        "pkill",
        "kill",
        "lsof",
        "strace",
        "truss",
        "gdb",
        "lldb",
        "nc",
        "ncat",
        "netcat",
        "socat",
        "ssh",
        "sftp",
        "scp",
        "python",
        "python3",
        "node",
        "uvicorn",
        "gunicorn",
        "docker",
        "podman",
        "kubectl",
        "helm",
        "terraform",
        "grep",
        "rg",
        "find",
        "env",
    ];

    fn takes_password_short_p(cmd: &str) -> bool {
        PASSWORD_SHORT_P_COMMANDS.contains(&cmd)
    }

    fn takes_benign_short_p(cmd: &str) -> bool {
        BENIGN_SHORT_P_COMMANDS.contains(&cmd)
    }

    fn current_argv_command(arguments: &[String], flag_idx: usize) -> Option<&str> {
        let slice = arguments.get(..flag_idx)?;
        for (i, word) in slice.iter().enumerate() {
            let trimmed = word.trim_matches(|c| c == '"' || c == '\'');
            if trimmed.is_empty()
                || matches!(
                    trimmed,
                    "env" | "sudo" | "command" | "exec" | "time" | "timeout"
                )
                || trimmed.contains('=')
            {
                continue;
            }
            if trimmed.starts_with('-') {
                // Arguments starting with flags (`["--header=...", ..., "-p", ...]`) have no
                // preceding binary name; avoid misclassifying later non-binary tokens as commands.
                if i == 0 {
                    return None;
                }
                continue;
            }
            return Some(trimmed.rsplit('/').next().unwrap_or(trimmed));
        }
        None
    }

    fn scan_or_redact_arguments_with_refs(
        arguments: &[String],
        canaries: &[&str],
        mut secrets: Option<&mut Vec<String>>,
    ) -> Vec<String> {
        let mut sorted_canaries: Vec<&str> =
            canaries.iter().copied().filter(|s| !s.is_empty()).collect();
        sorted_canaries.sort_by_key(|s| std::cmp::Reverse(s.len()));
        sorted_canaries.dedup();

        let mut out = Vec::with_capacity(arguments.len());
        let mut idx = 0;
        while let Some(arg) = arguments.get(idx) {
            let cmd_context = current_argv_command(arguments, idx);
            if let Some(val) = arguments.get(idx.saturating_add(1)) {
                let (inner, _) = strip_matching_quotes(val);
                if should_redact_two_arg_secret_flag(arg, cmd_context, inner) {
                    push_secret_and_prefixed_source(&mut secrets, inner);
                    out.push(arg.clone());
                    out.push(REDACTED.to_owned());
                    idx = idx.saturating_add(2);
                    continue;
                }
            }
            if is_header_flag(arg)
                && let Some(header_val) = arguments.get(idx.saturating_add(1))
            {
                out.push(arg.clone());
                out.push(redact_header_argument(
                    header_val,
                    &sorted_canaries,
                    &mut secrets,
                ));
                idx = idx.saturating_add(2);
                continue;
            }
            if is_user_flag(arg)
                && let Some(user_val) = arguments.get(idx.saturating_add(1))
            {
                out.push(arg.clone());
                out.push(redact_user_credential_arg(
                    user_val,
                    &sorted_canaries,
                    &mut secrets,
                ));
                idx = idx.saturating_add(2);
                continue;
            }
            if is_cookie_flag(arg)
                && let Some(cookie_val) = arguments.get(idx.saturating_add(1))
            {
                out.push(arg.clone());
                out.push(redact_cookie_arg(
                    cookie_val,
                    &sorted_canaries,
                    &mut secrets,
                ));
                idx = idx.saturating_add(2);
                continue;
            }
            out.push(redact_single_arg(
                arg,
                &sorted_canaries,
                cmd_context,
                &mut secrets,
            ));
            idx = idx.saturating_add(1);
        }
        out
    }

    pub(super) fn redact_arguments(arguments: &[String], canaries: &[String]) -> Vec<String> {
        let refs: Vec<&str> = canaries.iter().map(String::as_str).collect();
        redact_arguments_with_refs(arguments, &refs)
    }

    fn is_header_flag(arg: &str) -> bool {
        arg == "-H" || arg.eq_ignore_ascii_case("--header")
    }

    fn is_user_flag(arg: &str) -> bool {
        arg == "-u"
            || arg == "-U"
            || arg.eq_ignore_ascii_case("--user")
            || arg.eq_ignore_ascii_case("--proxy-user")
    }

    fn is_cookie_flag(arg: &str) -> bool {
        arg == "-b" || arg.eq_ignore_ascii_case("--cookie")
    }

    fn is_port_mapping_like(inner: &str) -> bool {
        inner.contains(':')
            && inner
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.'))
    }

    fn looks_like_attached_short_p_secret(inner: &str) -> bool {
        if inner.is_empty() || inner == REDACTED || inner.contains(REDACTED) {
            return false;
        }
        if inner.bytes().all(|b| b.is_ascii_digit()) || is_port_mapping_like(inner) {
            return false;
        }
        if inner == "rint0" || inner.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
            return false;
        }
        true
    }

    fn should_redact_attached_p_arg(cmd_context: Option<&str>, rhs: &str) -> bool {
        let (inner, quote) = strip_matching_quotes(rhs);
        if inner.is_empty() || inner == REDACTED || inner.contains(REDACTED) {
            return false;
        }
        if cmd_context.is_some_and(takes_password_short_p) {
            return true;
        }
        if cmd_context.is_some_and(takes_benign_short_p) {
            return false;
        }
        quote.is_some() || looks_like_attached_short_p_secret(inner)
    }

    fn should_redact_separate_p_arg(cmd_context: Option<&str>, val: &str) -> bool {
        let (inner, quote) = strip_matching_quotes(val.trim());
        if inner.is_empty() || inner == REDACTED || inner.contains(REDACTED) {
            return false;
        }
        if cmd_context.is_some_and(takes_password_short_p) {
            return true;
        }
        if cmd_context.is_some_and(takes_benign_short_p) {
            return false;
        }
        if quote.is_some() {
            return true;
        }
        if inner.starts_with('-')
            || inner.bytes().all(|b| b.is_ascii_digit())
            || is_port_mapping_like(inner)
            || matches!(inner, "." | "..")
            || inner.contains('/')
            || inner.contains('\\')
        {
            return false;
        }
        true
    }

    const OPENSSL_PASS_SOURCE_PREFIXES: &[&str] = &["pass:", "file:", "env:", "fd:"];

    fn push_secret_and_prefixed_source(secrets: &mut Option<&mut Vec<String>>, raw: &str) {
        push_secret(secrets, raw);
        for prefix in OPENSSL_PASS_SOURCE_PREFIXES {
            if let Some(rest) = raw.strip_prefix(prefix)
                && !rest.is_empty()
                && rest != REDACTED
                && !rest.contains(REDACTED)
            {
                push_secret(secrets, rest);
                break;
            }
        }
    }

    fn should_redact_separate_k_arg(cmd_context: Option<&str>, val: &str) -> bool {
        let (inner, _) = strip_matching_quotes(val.trim());
        if inner.is_empty() || inner == REDACTED || inner.contains(REDACTED) {
            return false;
        }
        if OPENSSL_PASS_SOURCE_PREFIXES
            .iter()
            .any(|prefix| inner.starts_with(prefix))
        {
            return true;
        }
        if cmd_context.is_some_and(|cmd| cmd.eq_ignore_ascii_case("curl")) {
            return false;
        }
        let lower = inner.to_ascii_lowercase();
        if inner.starts_with('-')
            || lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ws://")
            || lower.starts_with("wss://")
        {
            return false;
        }
        true
    }

    fn should_redact_two_arg_secret_flag(
        arg: &str,
        cmd_context: Option<&str>,
        next_val: &str,
    ) -> bool {
        if arg == "-p" {
            return should_redact_separate_p_arg(cmd_context, next_val);
        }
        if arg == "-k" {
            return should_redact_separate_k_arg(cmd_context, next_val);
        }
        let norm = arg.to_ascii_lowercase().replace('_', "-");
        matches!(
            norm.as_str(),
            "--token"
                | "--auth-token"
                | "--password"
                | "--passwd"
                | "--pass"
                | "-pass"
                | "-passin"
                | "--passin"
                | "-passout"
                | "--passout"
                | "--passphrase"
                | "--secret"
                | "--secret-key"
                | "--signing-key"
                | "--encryption-key"
                | "--api-key"
                | "--apikey"
                | "--access-token"
                | "--refresh-token"
                | "--client-secret"
                | "--private-key"
                | "--bearer"
                | "--bearer-token"
                | "--oauth2-bearer"
                | "--authorization"
                | "--auth"
                | "--auth-key"
                | "--credential"
                | "--credentials"
                | "--pin"
                | "--session-token"
                | "--session-key"
                | "--proxy-password"
                | "--proxy-pass"
        )
    }

    fn is_sensitive_header_name(name: &str) -> bool {
        let norm = name.trim().to_ascii_lowercase().replace('_', "-");
        if matches!(
            norm.as_str(),
            "content-type"
                | "accept"
                | "accept-encoding"
                | "accept-language"
                | "host"
                | "user-agent"
                | "cache-control"
                | "content-length"
                | "content-encoding"
                | "connection"
                | "origin"
                | "referer"
                | "x-request-id"
                | "x-correlation-id"
                | "x-trace-id"
                | "idempotency-key"
                | "if-match"
                | "if-none-match"
        ) {
            return false;
        }
        norm.split('-').any(|tok| {
            matches!(
                tok,
                "auth"
                    | "authorization"
                    | "token"
                    | "secret"
                    | "password"
                    | "passwd"
                    | "passphrase"
                    | "cookie"
                    | "cookies"
                    | "credential"
                    | "credentials"
                    | "bearer"
                    | "session"
                    | "signature"
                    | "sig"
                    | "apikey"
                    | "jwt"
                    | "key"
            )
        })
    }

    fn redact_header_argument(
        raw: &str,
        canaries: &[&str],
        secrets: &mut Option<&mut Vec<String>>,
    ) -> String {
        if let Some((name, rhs)) = raw.split_once(':')
            && is_sensitive_header_name(name)
        {
            let trimmed_rhs = rhs.trim_start();
            let ws_len = rhs.len().saturating_sub(trimmed_rhs.len());
            let ws = rhs.get(..ws_len).unwrap_or(" ");
            let lower_rhs = trimmed_rhs.to_ascii_lowercase();
            for scheme in ["bearer ", "basic ", "token ", "apikey ", "digest "] {
                if lower_rhs.starts_with(scheme) {
                    let matched_scheme = trimmed_rhs.get(..scheme.len()).unwrap_or(scheme);
                    let secret_part = trimmed_rhs.get(scheme.len()..).unwrap_or("");
                    push_secret(secrets, secret_part);
                    return format!("{name}:{ws}{matched_scheme}{REDACTED}");
                }
            }
            push_secret(secrets, trimmed_rhs);
            return format!("{name}:{ws}{REDACTED}");
        }
        redact_single_arg(raw, canaries, None, secrets)
    }

    fn redact_user_credential_arg(
        raw: &str,
        canaries: &[&str],
        secrets: &mut Option<&mut Vec<String>>,
    ) -> String {
        if let Some((user, pass)) = raw.split_once(':')
            && !pass.is_empty()
        {
            push_secret(secrets, pass);
            return format!("{user}:{REDACTED}");
        }
        redact_single_arg(raw, canaries, None, secrets)
    }

    fn is_cookie_file_path_like(raw: &str) -> bool {
        raw.starts_with('/')
            || raw.starts_with("./")
            || raw.starts_with("../")
            || raw.starts_with("~/")
            || raw.contains('/')
            || raw.contains('\\')
            || [
                ".txt", ".jar", ".db", ".sqlite", ".cookie", ".cookies", ".json",
            ]
            .iter()
            .any(|ext| raw.to_ascii_lowercase().ends_with(ext))
    }

    fn redact_cookie_arg(
        raw: &str,
        canaries: &[&str],
        secrets: &mut Option<&mut Vec<String>>,
    ) -> String {
        if raw.contains('=') {
            let parts: Vec<String> = raw
                .split(';')
                .map(|part| {
                    if let Some((k, v)) = part.split_once('=')
                        && !k.trim().is_empty()
                        && !v.trim().is_empty()
                    {
                        let (inner, quote) = strip_matching_quotes(v.trim());
                        push_secret(secrets, inner);
                        let mut out_val = String::new();
                        wrap_optional_quotes(&mut out_val, quote, REDACTED);
                        format!("{k}={out_val}")
                    } else {
                        redact_single_arg(part, canaries, None, secrets)
                    }
                })
                .collect();
            return parts.join(";");
        }
        if !is_cookie_file_path_like(raw) && !raw.trim().is_empty() {
            let (inner, quote) = strip_matching_quotes(raw.trim());
            push_secret(secrets, inner);
            let mut out = String::new();
            wrap_optional_quotes(&mut out, quote, REDACTED);
            return out;
        }
        redact_single_arg(raw, canaries, None, secrets)
    }

    fn is_sensitive_kv_key(key: &str) -> bool {
        let norm = key
            .trim_start_matches('-')
            .to_ascii_lowercase()
            .replace('-', "_");
        matches!(
            norm.as_str(),
            "token"
                | "auth_token"
                | "secret"
                | "password"
                | "passwd"
                | "pass"
                | "passin"
                | "passout"
                | "passphrase"
                | "api_key"
                | "apikey"
                | "authorization"
                | "auth"
                | "credential"
                | "credentials"
                | "bearer"
                | "bearer_token"
                | "oauth2_bearer"
                | "cookie"
                | "code_verifier"
                | "auth_code"
                | "private_key"
                | "secret_key"
                | "signing_key"
                | "encryption_key"
                | "access_token"
                | "refresh_token"
                | "client_secret"
                | "proxy_password"
                | "proxy_pass"
                | "pgpassword"
                | "mysql_pwd"
                | "session_id"
                | "session_token"
                | "session_key"
                | "pin"
                | "aws_secret_access_key"
                | "aws_session_token"
        ) || [
            "_token",
            "_secret",
            "_password",
            "_passwd",
            "_passphrase",
            "_api_key",
            "_apikey",
            "_key",
            "_credential",
            "_credentials",
            "_auth",
            "_bearer",
            "_session",
            "_pwd",
        ]
        .iter()
        .any(|suffix| norm.ends_with(suffix))
            || [
                "password",
                "passwd",
                "passphrase",
                "secret",
                "token",
                "apikey",
                "bearer",
            ]
            .iter()
            .any(|suf| norm.len() > suf.len() && norm.ends_with(suf))
    }

    fn looks_like_bare_positional_secret(raw: &str) -> bool {
        if raw.len() < 8
            || raw.starts_with('-')
            || raw.contains('/')
            || raw.contains('\\')
            || raw.contains("::")
            || raw.contains('.')
            || raw.contains('=')
            || raw.contains(':')
            || raw.bytes().any(|b| !b.is_ascii_graphic())
            || uuid::Uuid::parse_str(raw).is_ok()
        {
            return false;
        }
        let upper = raw.bytes().filter(u8::is_ascii_uppercase).count();
        let lower = raw.bytes().filter(u8::is_ascii_lowercase).count();
        let digit = raw.bytes().filter(u8::is_ascii_digit).count();
        (upper > 0 && digit > 0 && raw.len() >= 10)
            || (upper > 0 && lower > 0 && digit > 0 && raw.len() >= 8)
            || (digit >= 4 && (upper + lower) >= 4 && raw.len() >= 16 && !raw.starts_with("t_"))
    }

    fn redact_single_arg(
        raw: &str,
        canaries: &[&str],
        cmd_context: Option<&str>,
        secrets: &mut Option<&mut Vec<String>>,
    ) -> String {
        if let Some(prefix) = raw.get(..9)
            && prefix.eq_ignore_ascii_case("--header=")
            && let Some(rhs) = raw.get(9..)
        {
            return format!("{prefix}{}", redact_header_argument(rhs, canaries, secrets));
        }
        if let Some(rhs) = raw.strip_prefix("-H")
            && !rhs.is_empty()
        {
            let (inner, quote) = strip_matching_quotes(rhs);
            if inner
                .split_once(':')
                .is_some_and(|(name, _)| is_sensitive_header_name(name))
            {
                let mut out = String::from("-H");
                wrap_optional_quotes(
                    &mut out,
                    quote,
                    &redact_header_argument(inner, canaries, secrets),
                );
                return out;
            }
        }
        for eq_prefix_len in [7_usize, 13_usize] {
            if let Some(prefix) = raw.get(..eq_prefix_len)
                && (prefix.eq_ignore_ascii_case("--user=")
                    || prefix.eq_ignore_ascii_case("--proxy-user="))
                && let Some(rhs) = raw.get(eq_prefix_len..)
                && let Some((user, pass)) = rhs.split_once(':')
                && !pass.is_empty()
            {
                push_secret(secrets, pass);
                return format!("{prefix}{user}:{REDACTED}");
            }
        }
        if let Some(prefix) = raw.get(..9)
            && prefix.eq_ignore_ascii_case("--cookie=")
            && let Some(rhs) = raw.get(9..)
        {
            return format!("{prefix}{}", redact_cookie_arg(rhs, canaries, secrets));
        }
        if let Some(rhs) = raw.strip_prefix("-u").or_else(|| raw.strip_prefix("-U"))
            && !rhs.is_empty()
        {
            let flag = raw.get(..2).unwrap_or("-u");
            let (inner, quote) = strip_matching_quotes(rhs);
            if let Some((user, pass)) = inner.split_once(':')
                && !pass.is_empty()
            {
                push_secret(secrets, pass);
                let mut out = String::from(flag);
                wrap_optional_quotes(&mut out, quote, &format!("{user}:{REDACTED}"));
                return out;
            }
        }
        if let Some(rhs) = raw.strip_prefix("-b")
            && !rhs.is_empty()
        {
            let (inner, quote) = strip_matching_quotes(rhs);
            let mut out = String::from("-b");
            wrap_optional_quotes(
                &mut out,
                quote,
                &redact_cookie_arg(inner, canaries, secrets),
            );
            return out;
        }
        if let Some(rhs) = raw.strip_prefix("-p")
            && !matches!(
                raw.split_once('=')
                    .map_or(raw, |(k, _)| k)
                    .to_ascii_lowercase()
                    .as_str(),
                "-pass" | "-passin" | "-passout"
            )
            && should_redact_attached_p_arg(cmd_context, rhs)
        {
            let (inner, _) = strip_matching_quotes(rhs);
            push_secret(secrets, inner);
            return format!("-p{REDACTED}");
        }
        let s0 = redact_canaries(raw, canaries);
        let s1 = redact_pem_blocks(&s0);
        let s2 = redact_url_credentials(&s1, secrets);
        let s3 = redact_inline_kv_and_flags(&s2, canaries, secrets);
        let s4 = redact_auth_schemes(&s3, secrets);
        let s5 = redact_prefixed_tokens(&s4, secrets);
        if s5 == raw && looks_like_bare_positional_secret(raw) {
            push_secret(secrets, raw);
            return REDACTED.to_owned();
        }
        s5
    }

    fn redact_canaries(input: &str, canaries: &[&str]) -> String {
        let mut current = input.to_owned();
        for canary in canaries {
            if !canary.is_empty() && current.contains(canary) {
                current = current.replace(canary, REDACTED);
            }
        }
        current
    }

    fn redact_pem_blocks(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(begin) = rest.find("-----BEGIN ") {
            out.push_str(rest.get(..begin).unwrap_or(""));
            let after_begin = rest.get(begin..).unwrap_or("");
            if let Some(end_marker) = after_begin.find("-----END ")
                && let Some(after_end) = after_begin.get(end_marker..)
                && let Some(close_dashes) = after_end.get(9..).and_then(|s| s.find("-----"))
            {
                let total_skip = end_marker + 9 + close_dashes + 5;
                out.push_str(REDACTED);
                rest = after_begin.get(total_skip..).unwrap_or("");
                continue;
            }
            out.push_str(REDACTED);
            rest = "";
            break;
        }
        out.push_str(rest);
        out
    }

    fn redact_url_credentials(input: &str, secrets: &mut Option<&mut Vec<String>>) -> String {
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(scheme_pos) = rest.find("://") {
            let prefix_end = scheme_pos.saturating_add(3);
            out.push_str(rest.get(..prefix_end).unwrap_or(""));
            let after = rest.get(prefix_end..).unwrap_or("");
            let authority_end = after
                .find(|c: char| {
                    c.is_whitespace()
                        || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')' | '>' | ',' | ';')
                })
                .unwrap_or(after.len());
            let authority = after.get(..authority_end).unwrap_or("");
            if let Some(at_pos) = authority.rfind('@')
                && authority.get(..at_pos).is_some_and(|u| !u.is_empty())
                && authority
                    .get(at_pos.saturating_add(1)..)
                    .is_some_and(|h| !h.is_empty())
            {
                if let Some(userinfo) = authority.get(..at_pos) {
                    if let Some((_, pass)) = userinfo.split_once(':') {
                        push_secret(secrets, pass);
                    } else {
                        push_secret(secrets, userinfo);
                    }
                }
                out.push_str(REDACTED);
                out.push_str(authority.get(at_pos..).unwrap_or(""));
            } else {
                out.push_str(authority);
            }
            rest = after.get(authority_end..).unwrap_or("");
        }
        out.push_str(rest);
        out
    }

    fn find_kv_value_end(after_eq: &str) -> usize {
        if let Some((_, quote @ ('"' | '\''))) = after_eq.char_indices().next() {
            let mut escaped = false;
            for (pos, ch) in after_eq.char_indices().skip(1) {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' {
                    escaped = true;
                    continue;
                }
                if ch == quote {
                    return pos + ch.len_utf8();
                }
            }
            return after_eq.len();
        }
        let mut idx = 0_usize;
        while let Some(rest) = after_eq.get(idx..) {
            if rest.is_empty() {
                break;
            }
            if rest.starts_with(REDACTED) {
                idx += REDACTED.len();
                continue;
            }
            let Some(ch) = rest.chars().next() else {
                break;
            };
            if ch.is_whitespace() || matches!(ch, ';' | '&' | ',' | '"' | '\'' | ')' | '}' | ']') {
                break;
            }
            idx += ch.len_utf8();
        }
        idx
    }

    fn strip_matching_quotes(raw: &str) -> (&str, Option<char>) {
        if raw.len() >= 2
            && raw.starts_with('"')
            && raw.ends_with('"')
            && let Some(inner) = raw.get(1..raw.len().saturating_sub(1))
        {
            return (inner, Some('"'));
        }
        if raw.len() >= 2
            && raw.starts_with('\'')
            && raw.ends_with('\'')
            && let Some(inner) = raw.get(1..raw.len().saturating_sub(1))
        {
            return (inner, Some('\''));
        }
        (raw, None)
    }

    fn wrap_optional_quotes(out: &mut String, quote: Option<char>, value: &str) {
        if let Some(q) = quote {
            out.push(q);
            out.push_str(value);
            out.push(q);
        } else {
            out.push_str(value);
        }
    }

    fn is_inline_flag_value_allowed(after_ws: &str) -> bool {
        if after_ws.is_empty() || after_ws == "--" || after_ws.starts_with("-- ") {
            return false;
        }
        find_kv_value_end(after_ws) > 0
    }

    fn try_redact_inline_eq(
        key: &str,
        after_eq: &str,
        canaries: &[&str],
        out: &mut String,
        secrets: &mut Option<&mut Vec<String>>,
    ) -> Option<usize> {
        let val_end = find_kv_value_end(after_eq);
        let val_slice = after_eq.get(..val_end).unwrap_or("");
        let (inner, quote) = strip_matching_quotes(val_slice);
        let redacted = if is_sensitive_kv_key(key) {
            push_secret_and_prefixed_source(secrets, inner);
            REDACTED.to_owned()
        } else if key.eq_ignore_ascii_case("--header") {
            redact_header_argument(inner, canaries, secrets)
        } else if key.eq_ignore_ascii_case("--user") || key.eq_ignore_ascii_case("--proxy-user") {
            redact_user_credential_arg(inner, canaries, secrets)
        } else if key.eq_ignore_ascii_case("--cookie") {
            redact_cookie_arg(inner, canaries, secrets)
        } else {
            return None;
        };
        out.push_str(key);
        out.push('=');
        wrap_optional_quotes(out, quote, &redacted);
        Some(1 + val_end)
    }

    fn try_redact_inline_attached_header(
        key: &str,
        after_key: &str,
        canaries: &[&str],
        out: &mut String,
        secrets: &mut Option<&mut Vec<String>>,
    ) -> Option<usize> {
        let rhs = key.strip_prefix("-H")?;
        if rhs.is_empty() {
            return None;
        }
        let after_colon = after_key.strip_prefix(':')?;
        let is_sensitive = rhs
            .split_once(':')
            .is_some_and(|(h, _)| is_sensitive_header_name(h))
            || is_sensitive_header_name(rhs);
        if !is_sensitive {
            return None;
        }
        let trimmed_after = after_colon.trim_start();
        let ws_len = after_colon.len().saturating_sub(trimmed_after.len());
        let scheme_prefix_len = ["bearer ", "basic ", "token ", "apikey ", "digest "]
            .iter()
            .find(|s| trimmed_after.to_ascii_lowercase().starts_with(*s))
            .map_or(0, |s| s.len());
        let rest_after_scheme = trimmed_after.get(scheme_prefix_len..).unwrap_or("");
        let val_end = find_kv_value_end(rest_after_scheme);
        let consumed = ws_len
            .saturating_add(scheme_prefix_len)
            .saturating_add(val_end);
        let combined_raw = format!("{rhs}:{}", after_colon.get(..consumed).unwrap_or(""));
        let red = redact_header_argument(&combined_raw, canaries, secrets);
        out.push_str("-H");
        out.push_str(&red);
        Some(1 + consumed)
    }

    fn try_redact_inline_attached_user(
        key: &str,
        after_key: &str,
        out: &mut String,
        secrets: &mut Option<&mut Vec<String>>,
    ) -> Option<usize> {
        let (flag, user) = if let Some(u) = key.strip_prefix("-u") {
            ("-u", u)
        } else if let Some(u) = key.strip_prefix("-U") {
            ("-U", u)
        } else {
            return None;
        };
        if user.is_empty() {
            return None;
        }
        let after_colon = after_key.strip_prefix(':')?;
        let val_end = find_kv_value_end(after_colon);
        if val_end == 0 {
            return None;
        }
        if let Some(pass) = after_colon.get(..val_end) {
            let (inner, _) = strip_matching_quotes(pass);
            push_secret(secrets, inner);
        }
        out.push_str(flag);
        out.push_str(user);
        out.push(':');
        out.push_str(REDACTED);
        Some(1 + val_end)
    }

    fn current_segment_command(head: &str) -> Option<&str> {
        let seg = head
            .rsplit([';', '|', '&', '(', '`', '\n'])
            .next()
            .unwrap_or(head);
        for word in seg.split_whitespace() {
            let trimmed = word.trim_matches(|c| c == '"' || c == '\'');
            if trimmed.is_empty()
                || matches!(
                    trimmed,
                    "env" | "sudo" | "command" | "exec" | "time" | "timeout"
                )
                || trimmed.contains('=')
            {
                continue;
            }
            if trimmed.starts_with('-') {
                return None;
            }
            return Some(trimmed.rsplit('/').next().unwrap_or(trimmed));
        }
        None
    }

    fn try_redact_inline_attached_p(
        key: &str,
        cmd_context: Option<&str>,
        out: &mut String,
        secrets: &mut Option<&mut Vec<String>>,
    ) -> Option<usize> {
        if matches!(
            key.to_ascii_lowercase().as_str(),
            "-pass" | "-passin" | "-passout"
        ) {
            return None;
        }
        let rhs = key.strip_prefix("-p")?;
        if !should_redact_attached_p_arg(cmd_context, rhs) {
            return None;
        }
        let (inner, _) = strip_matching_quotes(rhs);
        push_secret(secrets, inner);
        out.push_str("-p");
        out.push_str(REDACTED);
        Some(0)
    }

    fn try_redact_inline_quoted_flag(
        key: &str,
        after_key: &str,
        canaries: &[&str],
        cmd_context: Option<&str>,
        out: &mut String,
        secrets: &mut Option<&mut Vec<String>>,
    ) -> Option<usize> {
        if !matches!(key, "-H" | "-u" | "-U" | "-p" | "-b")
            || !(after_key.starts_with('"') || after_key.starts_with('\''))
        {
            return None;
        }
        if key == "-p" && cmd_context.is_some_and(takes_benign_short_p) {
            return None;
        }
        let val_end = find_kv_value_end(after_key);
        if val_end == 0 {
            return None;
        }
        let val_slice = after_key.get(..val_end).unwrap_or("");
        let (inner, quote) = strip_matching_quotes(val_slice);
        let redacted = match key {
            "-H" => redact_header_argument(inner, canaries, secrets),
            "-u" | "-U" => redact_user_credential_arg(inner, canaries, secrets),
            "-b" => redact_cookie_arg(inner, canaries, secrets),
            "-p" => {
                push_secret(secrets, inner);
                REDACTED.to_owned()
            }
            _ => return None,
        };
        out.push_str(key);
        wrap_optional_quotes(out, quote, &redacted);
        Some(val_end)
    }

    fn try_redact_inline_ws_flag(
        key: &str,
        after_key: &str,
        canaries: &[&str],
        cmd_context: Option<&str>,
        out: &mut String,
        secrets: &mut Option<&mut Vec<String>>,
    ) -> Option<usize> {
        let first_ws = after_key.chars().next().filter(char::is_ascii_whitespace)?;
        let ws_len = after_key
            .char_indices()
            .take_while(|(_, c)| c.is_ascii_whitespace())
            .last()
            .map_or(first_ws.len_utf8(), |(idx, c)| idx + c.len_utf8());
        let after_ws = after_key
            .get(ws_len..)
            .filter(|s| is_inline_flag_value_allowed(s))?;
        let val_end = find_kv_value_end(after_ws);
        let val_slice = after_ws.get(..val_end).unwrap_or("");
        let (inner, quote) = strip_matching_quotes(val_slice);
        let redacted = if should_redact_two_arg_secret_flag(key, cmd_context, inner) {
            push_secret_and_prefixed_source(secrets, inner);
            out.push_str(key);
            out.push_str(after_key.get(..ws_len).unwrap_or(" "));
            wrap_optional_quotes(out, quote, REDACTED);
            return Some(ws_len + val_end);
        } else if is_header_flag(key) {
            redact_header_argument(inner, canaries, secrets)
        } else if is_user_flag(key) {
            redact_user_credential_arg(inner, canaries, secrets)
        } else if is_cookie_flag(key) {
            redact_cookie_arg(inner, canaries, secrets)
        } else {
            return None;
        };
        out.push_str(key);
        out.push_str(after_key.get(..ws_len).unwrap_or(" "));
        wrap_optional_quotes(out, quote, &redacted);
        Some(ws_len + val_end)
    }

    fn try_redact_inline_json_kv(
        slice: &str,
        out: &mut String,
        secrets: &mut Option<&mut Vec<String>>,
    ) -> Option<usize> {
        let (open_tok, close_tok) = if slice.starts_with("\\\"") {
            ("\\\"", "\\\"")
        } else if slice.starts_with("\\'") {
            ("\\'", "\\'")
        } else if slice.starts_with('"') {
            ("\"", "\"")
        } else if slice.starts_with('\'') {
            ("'", "'")
        } else {
            return None;
        };
        let after_open = slice.get(open_tok.len()..)?;
        let key_end = after_open.find(close_tok)?;
        if key_end == 0 || key_end > 64 {
            return None;
        }
        let key = after_open.get(..key_end)?;
        if !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || !is_sensitive_kv_key(key)
        {
            return None;
        }
        let after_key = after_open.get(key_end + close_tok.len()..)?;
        let ws1_len = after_key.len() - after_key.trim_start_matches(' ').len();
        let after_ws1 = after_key.get(ws1_len..)?;
        let after_colon = after_ws1.strip_prefix(':')?;
        let ws2_len = after_colon.len() - after_colon.trim_start_matches(' ').len();
        let val_start = after_colon.get(ws2_len..)?;

        let (val_consumed, val_replacement) =
            if val_start.starts_with("\\\"") || val_start.starts_with("\\'") {
                let vq = val_start.get(..2)?;
                let inner_rest = val_start.get(2..)?;
                let close_pos = inner_rest.find(vq)?;
                let inner = inner_rest.get(..close_pos)?;
                push_secret(secrets, inner);
                (2 + close_pos + 2, format!("{vq}{REDACTED}{vq}"))
            } else if val_start.starts_with('"') || val_start.starts_with('\'') {
                let vq = val_start.chars().next()?;
                let val_end = find_kv_value_end(val_start);
                let slice_q = val_start.get(..val_end)?;
                let (inner, _) = strip_matching_quotes(slice_q);
                push_secret(secrets, inner);
                (val_end, format!("{vq}{REDACTED}{vq}"))
            } else if val_start.starts_with(REDACTED) {
                (REDACTED.len(), REDACTED.to_owned())
            } else {
                let val_end = val_start
                    .find(|c: char| c.is_whitespace() || matches!(c, ',' | '}' | ']' | ';'))
                    .unwrap_or(val_start.len());
                if val_end == 0 {
                    return None;
                }
                let raw_val = val_start.get(..val_end)?;
                if matches!(raw_val, "null" | "true" | "false") {
                    return None;
                }
                push_secret(secrets, raw_val);
                (val_end, REDACTED.to_owned())
            };

        let prefix_len = open_tok.len() + key_end + close_tok.len() + ws1_len + 1 + ws2_len;
        out.push_str(slice.get(..prefix_len)?);
        out.push_str(&val_replacement);
        Some(prefix_len + val_consumed)
    }

    fn redact_inline_kv_and_flags(
        input: &str,
        canaries: &[&str],
        secrets: &mut Option<&mut Vec<String>>,
    ) -> String {
        let mut out = String::with_capacity(input.len());
        let mut i = 0;
        while let Some(slice) = input.get(i..) {
            if slice.is_empty() {
                break;
            }
            if let Some(consumed) = try_redact_inline_json_kv(slice, &mut out, secrets) {
                i += consumed;
                continue;
            }
            let prev = input.get(..i).and_then(|head| head.chars().next_back());
            let valid_start =
                prev.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
            if valid_start {
                let key_len = slice
                    .char_indices()
                    .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(*c, '_' | '-'))
                    .last()
                    .map_or(0, |(idx, c)| idx + c.len_utf8());
                if key_len > 0
                    && let Some(key) = slice.get(..key_len)
                    && let Some(after_key) = slice.get(key_len..)
                {
                    if let Some(after_eq) = after_key.strip_prefix('=')
                        && !after_eq.is_empty()
                        && let Some(consumed) =
                            try_redact_inline_eq(key, after_eq, canaries, &mut out, secrets)
                    {
                        i += key_len + consumed;
                        continue;
                    }
                    if let Some(consumed) = try_redact_inline_attached_header(
                        key, after_key, canaries, &mut out, secrets,
                    ) {
                        i += key_len + consumed;
                        continue;
                    }
                    if let Some(consumed) =
                        try_redact_inline_attached_user(key, after_key, &mut out, secrets)
                    {
                        i += key_len + consumed;
                        continue;
                    }
                    let cmd_context = current_segment_command(&out).map(str::to_owned);
                    if let Some(consumed) =
                        try_redact_inline_attached_p(key, cmd_context.as_deref(), &mut out, secrets)
                    {
                        i += key_len + consumed;
                        continue;
                    }
                    if let Some(consumed) = try_redact_inline_quoted_flag(
                        key,
                        after_key,
                        canaries,
                        cmd_context.as_deref(),
                        &mut out,
                        secrets,
                    ) {
                        i += key_len + consumed;
                        continue;
                    }
                    if let Some(consumed) = try_redact_inline_ws_flag(
                        key,
                        after_key,
                        canaries,
                        cmd_context.as_deref(),
                        &mut out,
                        secrets,
                    ) {
                        i += key_len + consumed;
                        continue;
                    }
                }
            }
            let Some(ch) = slice.chars().next() else {
                break;
            };
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    fn redact_auth_schemes(input: &str, secrets: &mut Option<&mut Vec<String>>) -> String {
        let mut out = String::with_capacity(input.len());
        let mut i = 0;
        while let Some(slice) = input.get(i..) {
            if slice.is_empty() {
                break;
            }
            let prev = input.get(..i).and_then(|head| head.chars().next_back());
            let word_boundary =
                prev.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
            let mut matched_len = 0_usize;
            if word_boundary {
                let lower = slice.to_ascii_lowercase();
                for scheme in [
                    "authorization: token ",
                    "authorization: bearer ",
                    "authorization:bearer ",
                    "authorization: basic ",
                    "bearer ",
                    "basic ",
                ] {
                    if lower.starts_with(scheme) {
                        let matched_scheme = slice.get(..scheme.len()).unwrap_or(scheme);
                        let after = slice.get(scheme.len()..).unwrap_or("");
                        let token_end = if after.starts_with(REDACTED) {
                            REDACTED.len()
                        } else {
                            after
                                .find(|c: char| {
                                    c.is_whitespace()
                                        || matches!(c, '"' | '\'' | ';' | ',' | ')' | '}' | '>')
                                })
                                .unwrap_or(after.len())
                        };
                        if token_end > 0 {
                            if let Some(tok) = after.get(..token_end) {
                                push_secret(secrets, tok);
                            }
                            out.push_str(matched_scheme);
                            out.push_str(REDACTED);
                            matched_len = scheme.len() + token_end;
                            break;
                        }
                    }
                }
            }
            if matched_len > 0 {
                i += matched_len;
                continue;
            }
            let Some(ch) = slice.chars().next() else {
                break;
            };
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    const PREFIXED_TOKEN_PREFIXES: &[&str] = &[
        "github_pat_",
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "rk_test_",
        "pk_live_",
        "pk_test_",
        "whsec_",
        "glpat-",
        "glsa_",
        "gldt-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "xoxs-",
        "pypi-",
        "ya29.",
        "AIza",
        "AKIA",
        "ASIA",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "npm_",
        "hf_",
        "sk-",
        "eyJ",
    ];

    fn redact_prefixed_tokens(input: &str, secrets: &mut Option<&mut Vec<String>>) -> String {
        let mut out = String::with_capacity(input.len());
        let mut i = 0;
        while let Some(slice) = input.get(i..) {
            if slice.is_empty() {
                break;
            }
            let prev = input.get(..i).and_then(|head| head.chars().next_back());
            let boundary = prev.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
            if boundary
                && let Some(prefix) = OPENSSL_PASS_SOURCE_PREFIXES
                    .iter()
                    .find(|&&p| slice.starts_with(p))
            {
                if slice
                    .get(prefix.len()..)
                    .is_some_and(|after| after.starts_with(REDACTED))
                {
                    out.push_str(prefix);
                    out.push_str(REDACTED);
                    i += prefix.len() + REDACTED.len();
                    continue;
                }
                let token_end = slice
                    .find(|c: char| {
                        c.is_whitespace()
                            || matches!(c, '"' | '\'' | ';' | ',' | ')' | '}' | ']' | '>' | '&')
                    })
                    .unwrap_or(slice.len());
                if token_end > prefix.len()
                    && let Some(tok) = slice.get(..token_end)
                    && let Some(rest) = tok.get(prefix.len()..)
                    && !rest.is_empty()
                    && rest != REDACTED
                    && !rest.contains(REDACTED)
                {
                    push_secret(secrets, tok);
                    push_secret(secrets, rest);
                    out.push_str(prefix);
                    out.push_str(REDACTED);
                    i += token_end;
                    continue;
                }
            }
            if boundary
                && let Some(prefix) = PREFIXED_TOKEN_PREFIXES
                    .iter()
                    .find(|&&p| slice.starts_with(p))
            {
                let token_end = slice
                    .find(|c: char| {
                        c.is_whitespace()
                            || matches!(c, '"' | '\'' | ';' | ',' | ')' | '}' | ']' | '>' | '&')
                    })
                    .unwrap_or(slice.len());
                if token_end > prefix.len() {
                    if let Some(tok) = slice.get(..token_end) {
                        push_secret(secrets, tok);
                    }
                    out.push_str(REDACTED);
                    i += token_end;
                    continue;
                }
            }
            let Some(ch) = slice.chars().next() else {
                break;
            };
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }
}

/// Enregistre de façon éphémère et bornée des canaris supplémentaires pour masquer leurs
/// occurrences littérales lors du prochain `prepare_tx` de `terminal_id`.
pub fn register_ephemeral_arg_redaction_canaries(terminal_id: TerminalId, canaries: Vec<String>) {
    arg_redaction::register_ephemeral(terminal_id, canaries);
}

/// Supprime et zéroïse les canaris éphémères enregistrés pour `terminal_id` en cas d'abandon avant `prepare_tx`.
pub fn clear_ephemeral_arg_redaction_canaries(terminal_id: TerminalId) {
    drop(arg_redaction::take_ephemeral(terminal_id));
}

/// Consomme et retire les canaris éphémères enregistrés pour `terminal_id`.
fn take_ephemeral_arg_redaction_canaries(
    terminal_id: TerminalId,
) -> Vec<arg_redaction::ZeroizedCanary> {
    arg_redaction::take_ephemeral(terminal_id)
}

/// Masque les arguments sensibles d'une invocation terminal avant toute persistance en base.
#[must_use]
pub fn redact_sensitive_cli_arguments_with_canaries(
    arguments: &[String],
    canaries: &[String],
) -> Vec<String> {
    arg_redaction::redact_arguments(arguments, canaries)
}

/// Extrait les valeurs sensibles reconnues depuis une ligne de commande terminal afin d'alimenter
/// le rédacteur mémoire du `LogSpool` sans les persister en base.
#[must_use]
pub fn extract_sensitive_cli_values(arguments: &[String]) -> Vec<String> {
    arg_redaction::extract_sensitive_cli_values(arguments)
}

/// Extrait les valeurs sensibles reconnues depuis les variables d'environnement explicites d'un
/// profil terminal afin d'alimenter le rédacteur mémoire du `LogSpool`.
#[must_use]
pub fn extract_sensitive_env_values<'a>(
    variables: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<String> {
    arg_redaction::extract_sensitive_env_values(variables)
}

#[cfg(test)]
#[expect(
    clippy::indexing_slicing,
    reason = "Indices fixes vérifiés dans les vecteurs de test unitaire"
)]
mod w3b_arg_redaction_tests {
    use super::*;

    #[test]
    fn redacts_cli_secret_patterns_and_preserves_benign_arguments() {
        let args = vec![
            "-c".to_owned(),
            "env API_KEY=topsecret123 echo ok".to_owned(),
            "--token=sk-live-secret999".to_owned(),
            "--password".to_owned(),
            "hunter2".to_owned(),
            "-H".to_owned(),
            "Authorization: Bearer bearer_tok_555".to_owned(),
            "https://alice:pw99@git.example.com/repo.git".to_owned(),
            "ghp_githubsecret123".to_owned(),
            "xoxb-slacksecret456".to_owned(),
            "AKIAIOSFODNN7EXAMPLE".to_owned(),
            "--exact".to_owned(),
            "literal; not a shell".to_owned(),
            "CUSTOM_CANARY_TOKEN".to_owned(),
        ];
        let redacted = redact_sensitive_cli_arguments_with_canaries(
            &args,
            &[String::from("CUSTOM_CANARY_TOKEN")],
        );
        assert_eq!(redacted[0], "-c");
        assert_eq!(redacted[1], "env API_KEY=[REDACTED] echo ok");
        assert_eq!(redacted[2], "--token=[REDACTED]");
        assert_eq!(redacted[3], "--password");
        assert_eq!(redacted[4], "[REDACTED]");
        assert_eq!(redacted[5], "-H");
        assert_eq!(redacted[6], "Authorization: Bearer [REDACTED]");
        assert_eq!(redacted[7], "https://[REDACTED]@git.example.com/repo.git");
        assert_eq!(redacted[8], "[REDACTED]");
        assert_eq!(redacted[9], "[REDACTED]");
        assert_eq!(redacted[10], "[REDACTED]");
        assert_eq!(redacted[11], "--exact");
        assert_eq!(redacted[12], "literal; not a shell");
        assert_eq!(redacted[13], "[REDACTED]");
    }

    #[test]
    fn redacts_single_arg_headers_underscore_flags_dash_values_user_pass_and_short_p() {
        let args = vec![
            "--header=X-Api-Key: header_secret_111".to_owned(),
            "--header=Authorization: Token tok_secret_222".to_owned(),
            "-HX-Api-Key: attached_secret_333".to_owned(),
            "--api_key".to_owned(),
            "underscore_api_444".to_owned(),
            "--secret_key".to_owned(),
            "underscore_sec_555".to_owned(),
            "--access_token".to_owned(),
            "underscore_acc_666".to_owned(),
            "--refresh_token".to_owned(),
            "underscore_ref_777".to_owned(),
            "--client_secret".to_owned(),
            "underscore_cli_888".to_owned(),
            "--private_key".to_owned(),
            "underscore_priv_999".to_owned(),
            "-c".to_owned(),
            "tool --token -secretDashTok --header=\"Authorization: Token inline_tok_000\""
                .to_owned(),
            "--user".to_owned(),
            "alice:userpass_aaa".to_owned(),
            "-u".to_owned(),
            "bob".to_owned(),
            "-ubob:shortuser_bbb".to_owned(),
            "-p".to_owned(),
            "short_pw_ccc".to_owned(),
            "-pattached_pw_ddd".to_owned(),
            "-c".to_owned(),
            "curl -uinlineuser:inline_pass_eee -H\"Authorization: Bearer inline_bearer_fff\" https://example.com".to_owned(),
        ];
        let redacted = redact_sensitive_cli_arguments_with_canaries(&args, &[]);
        let re_redacted = redact_sensitive_cli_arguments_with_canaries(&redacted, &[]);
        assert_eq!(
            re_redacted, redacted,
            "redaction must be strictly idempotent across all 30 forms"
        );
        for secret in [
            "header_secret_111",
            "tok_secret_222",
            "attached_secret_333",
            "underscore_api_444",
            "underscore_sec_555",
            "underscore_acc_666",
            "underscore_ref_777",
            "underscore_cli_888",
            "underscore_priv_999",
            "-secretDashTok",
            "inline_tok_000",
            "userpass_aaa",
            "shortuser_bbb",
            "short_pw_ccc",
            "attached_pw_ddd",
            "inline_pass_eee",
            "inline_bearer_fff",
        ] {
            assert!(
                !redacted.iter().any(|r| r.contains(secret)),
                "redacted args leaked '{secret}': {redacted:?}"
            );
        }
        assert_eq!(redacted[0], "--header=X-Api-Key: [REDACTED]");
        assert_eq!(redacted[1], "--header=Authorization: Token [REDACTED]");
        assert_eq!(redacted[2], "-HX-Api-Key: [REDACTED]");
        assert_eq!(
            redacted[16],
            "tool --token [REDACTED] --header=\"Authorization: Token [REDACTED]\""
        );
        assert_eq!(redacted[18], "alice:[REDACTED]");
        assert_eq!(redacted[20], "bob");
        assert_eq!(redacted[21], "-ubob:[REDACTED]");
        assert_eq!(redacted[23], "[REDACTED]");
        assert_eq!(redacted[24], "-p[REDACTED]");
        assert_eq!(
            redacted[26],
            "curl -uinlineuser:[REDACTED] -H\"Authorization: Bearer [REDACTED]\" https://example.com"
        );
    }

    fn build_thirty_canary_forms(
        canary: &dyn Fn(&str) -> String,
    ) -> Vec<(&'static str, Vec<String>)> {
        let mut forms = build_canary_forms_a01_to_a15(canary);
        forms.extend(build_canary_forms_a16_to_a30(canary));
        forms
    }

    fn build_canary_forms_a01_to_a15(
        canary: &dyn Fn(&str) -> String,
    ) -> Vec<(&'static str, Vec<String>)> {
        vec![
            (
                "A01",
                vec![
                    "-H".into(),
                    format!("Authorization: Bearer {}", canary("A01")),
                ],
            ),
            (
                "A02",
                vec!["--header".into(), format!("X-Api-Key: {}", canary("A02"))],
            ),
            ("A03", vec!["-u".into(), format!("alice:{}", canary("A03"))]),
            ("A04", vec!["-p".into(), canary("A04")]),
            ("A05", vec![format!("-p{}", canary("A05"))]),
            ("A06", vec!["--api_key".into(), canary("A06")]),
            ("A07", vec![format!("--api-key={}", canary("A07"))]),
            (
                "A08",
                vec![
                    "-c".into(),
                    format!(
                        "curl -H \"Authorization: Bearer {}\" https://example.invalid/",
                        canary("A08")
                    ),
                ],
            ),
            (
                "A09",
                vec![format!("-HAuthorization: Bearer {}", canary("A09"))],
            ),
            ("A10", vec![format!("--password={}", canary("A10"))]),
            ("A11", vec![format!("-ualice:{}", canary("A11"))]),
            (
                "A12",
                vec![format!("https://alice:{}@example.invalid/p", canary("A12"))],
            ),
            ("A13", vec!["--passphrase".into(), canary("A13")]),
            (
                "A14",
                vec!["-H".into(), format!("X-Custom-Auth: {}", canary("A14"))],
            ),
            (
                "A15",
                vec![
                    "-c".into(),
                    format!("export PGPASSWORD={}; psql", canary("A15")),
                ],
            ),
        ]
    }

    fn build_canary_forms_a16_to_a30(
        canary: &dyn Fn(&str) -> String,
    ) -> Vec<(&'static str, Vec<String>)> {
        vec![
            (
                "A16",
                vec![
                    "-d".into(),
                    format!("{{\"password\":\"{}\"}}", canary("A16")),
                ],
            ),
            (
                "A17",
                vec![
                    "--data-urlencode".into(),
                    format!("client_secret={}", canary("A17")),
                ],
            ),
            (
                "A18",
                vec!["-c".into(), format!("mysql -p{} -u root", canary("A18"))],
            ),
            ("A19", vec!["--oauth2-bearer".into(), canary("A19")]),
            (
                "A20",
                vec!["--proxy-user".into(), format!("bob:{}", canary("A20"))],
            ),
            (
                "A21",
                vec!["-b".into(), format!("session={}", canary("A21"))],
            ),
            (
                "A22",
                vec!["-e".into(), format!("SECRET_KEY={}", canary("A22"))],
            ),
            (
                "A23",
                vec![format!("--header=Authorization: Bearer {}", canary("A23"))],
            ),
            (
                "A24",
                vec![
                    "-H".into(),
                    format!("authorization:Bearer {}", canary("A24")),
                ],
            ),
            (
                "A25",
                vec![
                    "-c".into(),
                    format!("sshpass -p {} ssh host", canary("A25")),
                ],
            ),
            (
                "A26",
                vec![
                    "-c".into(),
                    format!("curl -u alice:{} https://example.invalid/", canary("A26")),
                ],
            ),
            ("A27", vec!["--token".into(), canary("A27")]),
            (
                "A28",
                vec!["-c".into(), format!("TOKEN={} ./run", canary("A28"))],
            ),
            (
                "A29",
                vec![
                    "-c".into(),
                    format!(
                        "curl --header \"X-Api-Key: {}\" https://example.invalid/",
                        canary("A29")
                    ),
                ],
            ),
            ("A30", vec![canary("A30")]),
        ]
    }

    #[test]
    fn aud_unl_017_redacts_openssl_pass_flags_k_prefixed_sources_and_inline_bearer() {
        let args = vec![
            "openssl".to_owned(),
            "pkcs12".to_owned(),
            "-in".to_owned(),
            "a.p12".to_owned(),
            "-passin".to_owned(),
            "pass:supersecret_passin_1".to_owned(),
            "-passout".to_owned(),
            "pass:supersecret_passout_2".to_owned(),
            "-pass".to_owned(),
            "env:SUPERSECRET_ENV_3".to_owned(),
            "--passin".to_owned(),
            "file:/tmp/supersecret_file_4.txt".to_owned(),
            "-passin=pass:supersecret_eq_5".to_owned(),
            "--passout=fd:37".to_owned(),
            "--pass=env:SUPERSECRET_EQ_ENV_6".to_owned(),
            "-k".to_owned(),
            "supersecret_k_7".to_owned(),
            "pass:bare_pass_8".to_owned(),
            "file:/tmp/bare_file_9".to_owned(),
            "env:BARE_ENV_10".to_owned(),
            "fd:42".to_owned(),
            "-c".to_owned(),
            "openssl enc -k inline_k_11 -passin pass:inline_passin_12 -passin=file:/tmp/inline_file_13 && bearer inline_bearer_14".to_owned(),
        ];
        let redacted = redact_sensitive_cli_arguments_with_canaries(&args, &[]);
        let re_redacted = redact_sensitive_cli_arguments_with_canaries(&redacted, &[]);
        assert_eq!(re_redacted, redacted, "redaction must remain idempotent");

        for secret in [
            "supersecret_passin_1",
            "supersecret_passout_2",
            "SUPERSECRET_ENV_3",
            "/tmp/supersecret_file_4.txt",
            "supersecret_eq_5",
            "37",
            "SUPERSECRET_EQ_ENV_6",
            "supersecret_k_7",
            "bare_pass_8",
            "/tmp/bare_file_9",
            "BARE_ENV_10",
            "42",
            "inline_k_11",
            "inline_passin_12",
            "/tmp/inline_file_13",
            "inline_bearer_14",
        ] {
            assert!(
                !redacted.iter().any(|item| item.contains(secret)),
                "redacted args leaked '{secret}': {redacted:?}"
            );
        }
        assert_eq!(redacted[0], "openssl");
        assert_eq!(redacted[2], "-in");
        assert_eq!(redacted[3], "a.p12");

        let extracted = extract_sensitive_cli_values(&args);
        for secret in [
            "supersecret_passin_1",
            "supersecret_passout_2",
            "supersecret_eq_5",
            "supersecret_k_7",
            "inline_passin_12",
            "inline_bearer_14",
        ] {
            assert!(
                extracted.iter().any(|val| val.contains(secret)),
                "extracted spool redaction values missed '{secret}': {extracted:?}"
            );
        }

        // Benign curl -k https://... must preserve the target URL.
        let curl_k = vec![
            "curl".to_owned(),
            "-k".to_owned(),
            "https://example.com/health".to_owned(),
        ];
        let curl_redacted = redact_sensitive_cli_arguments_with_canaries(&curl_k, &[]);
        assert_eq!(curl_redacted[2], "https://example.com/health");
    }

    #[test]
    fn redacts_all_thirty_canary_argument_forms_a01_to_a30_preserving_benign() {
        let canary = |tag: &str| format!("CANARI-02-{tag}-99aabbccddee");
        let forms = build_thirty_canary_forms(&canary);

        let mut args = Vec::new();
        for (_, form_args) in &forms {
            args.extend(form_args.iter().cloned());
        }
        // Append benign arguments that MUST remain intact across all existing contracts
        let benign = vec![
            "--exact".to_owned(),
            "literal; not a shell".to_owned(),
            "-u".to_owned(),
            "bob".to_owned(),
            "20".to_owned(),
            "ready".to_owned(),
            "reattach_scenarios::terminal_worker_entrypoint".to_owned(),
            "terminal-ready\n".to_owned(),
            "-H".to_owned(),
            "Content-Type: application/json".to_owned(),
            "-c".to_owned(),
            "find . -print".to_owned(),
            "-b".to_owned(),
            "/tmp/cookies.txt".to_owned(),
            "00000000-0000-4000-8000-000000000001".to_owned(),
        ];
        let benign_start = args.len();
        args.extend(benign.iter().cloned());

        // Must redact all 30 forms with ZERO pre-registered external canaries
        let redacted = redact_sensitive_cli_arguments_with_canaries(&args, &[]);
        let re_redacted = redact_sensitive_cli_arguments_with_canaries(&redacted, &[]);
        assert_eq!(
            re_redacted, redacted,
            "redaction must be strictly idempotent across all 30 forms"
        );
        for (id, _) in &forms {
            let needle = canary(id);
            assert!(
                !redacted.iter().any(|item| item.contains(&needle)),
                "form {id} leaked raw canary '{needle}' into redacted SQLite args: {redacted:?}"
            );
        }
        for (idx, expected) in benign.iter().enumerate() {
            assert_eq!(
                &redacted[benign_start + idx],
                expected,
                "benign arg {expected:?} must be preserved"
            );
        }

        let extracted = extract_sensitive_cli_values(&args);
        for (id, _) in &forms {
            let needle = canary(id);
            assert!(
                extracted.iter().any(|item| item == &needle),
                "form {id} raw secret '{needle}' missing from extract_sensitive_cli_values: {extracted:?}"
            );
        }
        for safe in [
            "--exact",
            "literal; not a shell",
            "bob",
            "ready",
            "Content-Type: application/json",
            "find . -print",
            "/tmp/cookies.txt",
            "00000000-0000-4000-8000-000000000001",
        ] {
            assert!(
                !extracted.iter().any(|item| item == safe),
                "benign value '{safe}' must not be extracted as canary"
            );
        }
    }

    #[test]
    fn preserves_benign_short_p_flags_and_values_without_canary_false_positives() {
        let benign_cmds: &[&[&str]] = &[
            &["mkdir", "-p", "build"],
            &["-c", "mkdir -p build"],
            &["/bin/mkdir", "-p", "target/out"],
            &["cp", "-p", "source.txt", "dest.txt"],
            &["find", ".", "-print"],
            &["find", ".", "-print0"],
            &["-c", "find . -print0"],
            &["app", "-profile", "-port", "-path", "-p8080"],
            &["-c", "server -p8080 --listen 0.0.0.0"],
            &["nc", "-p", "8080", "127.0.0.1", "9000"],
            &["cargo", "test", "-p", "unleash-store"],
            &["docker", "run", "-p", "8080:80", "nginx"],
            &["docker", "run", "-p8080:80", "nginx"],
            &["ssh", "-p", "2222", "deploy@example.invalid"],
        ];

        for raw_slice in benign_cmds {
            let args: Vec<String> = raw_slice.iter().map(|s| (*s).to_owned()).collect();
            let redacted = redact_sensitive_cli_arguments_with_canaries(&args, &[]);
            assert_eq!(
                redacted, args,
                "benign -p command must not be redacted: {args:?}"
            );
            let extracted = extract_sensitive_cli_values(&args);
            assert!(
                extracted.is_empty(),
                "benign -p command must not produce log canaries: args={args:?}, extracted={extracted:?}"
            );
        }

        // Mixed compound command: benign segment must stay untouched while password segment is redacted.
        let mixed = vec![
            "-c".to_owned(),
            "mkdir -p build && mysql -pMyDbPass99 -u root && sshpass -p SshSecret42 ssh host"
                .to_owned(),
        ];
        let mixed_redacted = redact_sensitive_cli_arguments_with_canaries(&mixed, &[]);
        assert_eq!(
            mixed_redacted[1],
            "mkdir -p build && mysql -p[REDACTED] -u root && sshpass -p [REDACTED] ssh host"
        );
        let mixed_extracted = extract_sensitive_cli_values(&mixed);
        assert!(mixed_extracted.contains(&"MyDbPass99".to_owned()));
        assert!(mixed_extracted.contains(&"SshSecret42".to_owned()));
        assert!(!mixed_extracted.contains(&"build".to_owned()));
    }
}
