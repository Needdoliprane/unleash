// SPDX-License-Identifier: Apache-2.0
//! Durable reservation and completion of the restricted Git fast-forward preparation.

mod mandate;

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unleash_domain::{
    ActionId, ActionState, ActorId, DaemonMode, DispatchId, Fence, LineageFence, ProjectId, Revision,
    Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, EventCausationKind, GitObjectId, ReasonCode, ReceiptState,
    Sensitivity, canonical_sha256, compute_command_digest_v2,
    git_integration::{IntegrationStrategy, PrepareIntegrationPayload},
    is_worktree_branch_ref,
};
use uuid::Uuid;

use crate::{
    AggregateKind, BrokerCause, BrokerIntent, BrokerObservationCause, BrokerPhase, CallerAuthority,
    CommandMutation, CommitCommandRequest, CommitOutcome, DaemonStateRow, DirectIntegrationTarget,
    EventAppendSpec, IntegrationCandidateId, IntegrationTargetPrecondition,
    PreparedIntegrationCandidateInput, StoreConfig, StoreError, UnleashStore, WriteCriticality,
    commands::{classify_command_replay, read_daemon_state_conn},
    integration_candidates::record_candidate_with_id_tx,
    policies_secrets::require_human_decider,
};

use self::mandate::Mandate;

pub(crate) const COMMAND: &str = "PrepareIntegration";

/// Broker verb restricted to a reserved detached preparation worktree.
pub const PREPARE_INTEGRATION_WORKTREE_VERB: &str = "git.prepare_integration_worktree";

/// A completed command is replayed before any Git observation or effect.
pub enum PrepareIntegrationOutcome<T> {
    /// The original completed receipt.
    Replay(CommandReceipt),
    /// The exact newly authorized stage.
    Proceed(Box<T>),
}

/// Caller and exact immutable workflow inputs resolved for the requested preparation.
pub struct IntegrationPreparationDraft {
    command: CommandEnvelope,
    actor: ActorId,
    command_digest: Sha256Digest,
    mandate: Mandate,
    payload: PrepareIntegrationPayload,
    schema_and_inputs: (Value, Value),
}

impl IntegrationPreparationDraft {
    /// The registered repository, resolved from project and repo ID.
    pub fn repository(&self) -> &Path {
        Path::new(&self.mandate.repository)
    }

    /// The validated payload with fixed OIDs and target.
    pub const fn payload(&self) -> &PrepareIntegrationPayload {
        &self.payload
    }

    /// Pinned schema and inputs for the harness's offline contract validator.
    pub const fn schema_and_inputs(&self) -> (&Value, &Value) {
        (&self.schema_and_inputs.0, &self.schema_and_inputs.1)
    }
}

/// Facts read under the Git preparation profile before reserving an effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FastForwardGitEvidence {
    /// Fingerprint of the qualified Git profile and version.
    pub profile_digest: Sha256Digest,
    /// Exact ordered parents of the source commit.
    pub parents: Vec<GitObjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Reservation {
    attempt: Uuid,
    command_id: unleash_domain::CommandId,
    command_digest: Sha256Digest,
    actor: ActorId,
    mandate: Mandate,
    payload: PrepareIntegrationPayload,
    git: FastForwardGitEvidence,
    worktree_id: Uuid,
    worktree: PathBuf,
    candidate: Uuid,
    action: ActionId,
    fence: LineageFence,
    deadline: TimestampMs,
}

/// Authorizes one broker action on a reserved worktree path.
#[derive(Debug, Clone)]
pub struct IntegrationWorktreeReservation {
    command: CommandEnvelope,
    record: Reservation,
}

impl IntegrationWorktreeReservation {
    /// Exact action identity allocated by the writer.
    pub const fn action_id(&self) -> ActionId {
        self.record.action
    }

    /// Event of the effective Run start supporting this action.
    pub const fn cause(&self) -> Uuid {
        self.record.mandate.cause
    }

    /// Active principal that owns the mandate.
    pub const fn principal(&self) -> &ActorId {
        &self.record.mandate.principal
    }

    /// Exact project, scope and policy revisions for broker authorization.
    pub const fn authority(&self) -> (ProjectId, Revision, Revision) {
        let mandate = &self.record.mandate;
        (mandate.project, mandate.project_revision, mandate.policy_revision)
    }

    /// Fingerprint of the exact effective broker policy used for this reservation.
    pub const fn policy_digest(&self) -> Sha256Digest {
        self.record.mandate.policy_digest
    }

    /// Current daemon incarnation, independent of target-ref leases.
    pub const fn fence(&self) -> LineageFence {
        self.record.fence
    }

    /// Latest dispatch and observation deadline for this reservation.
    pub const fn deadline(&self) -> TimestampMs {
        self.record.deadline
    }

    /// Exact registered repository and server-selected worktree paths.
    pub fn paths(&self) -> (&Path, &Path) {
        (Path::new(&self.record.mandate.repository), &self.record.worktree)
    }

    /// Request with the pinned Git coordinates.
    pub const fn payload(&self) -> &PrepareIntegrationPayload {
        &self.record.payload
    }

    /// Git facts observed at reservation, rechecked before dispatch.
    pub const fn git_evidence(&self) -> &FastForwardGitEvidence {
        &self.record.git
    }

    /// Canonical digest binding the entire reserved preparation to the broker.
    ///
    /// # Errors
    /// Returns a protocol error if the reservation cannot be encoded.
    pub fn payload_digest(&self) -> Result<Sha256Digest, StoreError> {
        Ok(canonical_sha256(&self.record)?)
    }

    /// Digest of the exact detached worktree and unchanged target observed by the executor.
    ///
    /// # Errors
    /// Returns a protocol error if the observation cannot be encoded.
    pub fn observation_digest(&self, dispatch: DispatchId) -> Result<Sha256Digest, StoreError> {
        Ok(canonical_sha256(&self.record.observation(dispatch))?)
    }
}

/// Verified broker outcome passed through the canonical command writer.
#[derive(Debug, Clone)]
pub struct CompletedIntegrationPreparation {
    record: Reservation,
    dispatch: DispatchId,
}

impl UnleashStore {
    /// Classify replay and resolve the pinned Run before performing any Git I/O.
    ///
    /// # Errors
    /// Refuses missing or stale authority, incompatible policy and unsupported preparation inputs.
    pub fn inspect_integration_preparation(
        &self,
        command: CommandEnvelope,
        caller: CallerAuthority,
    ) -> Result<PrepareIntegrationOutcome<IntegrationPreparationDraft>, StoreError> {
        require_human_decider(&caller, COMMAND)?;
        let digest = compute_command_digest_v2(&command)?;
        let now = self.config().clock.now_ms();
        self.read_snapshot(|conn, _| {
            let daemon = read_daemon_state_conn(conn)?;
            if let Some(receipt) = classify(conn, &daemon, &caller.actor_id, &command, digest)? {
                return Ok(PrepareIntegrationOutcome::Replay(receipt));
            }
            ready(&daemon)?;
            let (project, payload) = decode(&command, &caller.actor_id)?;
            let mandate = Mandate::read(conn, &daemon, now, project, &caller.actor_id, &payload)?;
            let schema_and_inputs =
                mandate.pinned_inputs(conn, self.config(), command.command_id, &payload)?;
            Ok(PrepareIntegrationOutcome::Proceed(Box::new(
                IntegrationPreparationDraft {
                    command,
                    actor: caller.actor_id,
                    command_digest: digest,
                    mandate,
                    payload,
                    schema_and_inputs,
                },
            )))
        })
    }

    /// Reserve the exact action and worktree before the broker can dispatch.
    ///
    /// # Errors
    /// Refuses stale rights, a conflicting command, or a reservation inside the source checkout.
    pub fn reserve_integration_worktree(
        &self,
        draft: IntegrationPreparationDraft,
        git: FastForwardGitEvidence,
    ) -> Result<PrepareIntegrationOutcome<IntegrationWorktreeReservation>, StoreError> {
        let config = self.config().clone();
        let data_root = config.data_root.canonicalize()?;
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_conn(tx)?;
            if let Some(receipt) = classify(
                tx,
                &daemon,
                &draft.actor,
                &draft.command,
                draft.command_digest,
            )? {
                return Ok(PrepareIntegrationOutcome::Replay(receipt));
            }
            ready(&daemon)?;
            let reservation = new_reservation(tx, &config, &daemon, now, &data_root, &draft, git)?;
            insert_reservation(tx, now, &reservation)?;
            Ok(PrepareIntegrationOutcome::Proceed(Box::new(
                IntegrationWorktreeReservation {
                    command: draft.command,
                    record: reservation,
                },
            )))
        })
    }

    /// Confirm the live reservation and the exact committed broker dispatch before Git.
    ///
    /// # Errors
    /// Refuses a stale or changed mandate, or a marker that does not authorize this effect.
    pub fn verify_integration_worktree_dispatch(
        &self,
        reservation: IntegrationWorktreeReservation,
        dispatch: DispatchId,
    ) -> Result<(), StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_conn(tx)?;
            let record = &reservation.record;
            crate::broker_writer::validate_execution_dispatch_tx(
                tx, &daemon, now, record.action, dispatch,
            )?;
            record.require_pending(tx, &daemon, now)?;
            record.require_pinned_inputs(tx, &config)
        })
    }

    /// Finalize the reserved result with its event and completed receipt.
    ///
    /// # Errors
    /// Refuses a stale preparation or an effect without the observed broker proof.
    pub fn complete_integration_preparation(
        &self,
        reservation: IntegrationWorktreeReservation,
        dispatch: DispatchId,
    ) -> Result<CommitOutcome, StoreError> {
        let record = reservation.record;
        self.commit_command(CommitCommandRequest {
            actor_id: record.actor.clone(),
            envelope: reservation.command,
            target_aggregate: AggregateKind::IntegrationAttempt,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: Some(record.result_ref()),
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::CompleteIntegrationPreparation(Box::new(
                CompletedIntegrationPreparation { record, dispatch },
            )),
            events: Vec::new(),
            capacity_reservations: Vec::new(),
            budget_reservations: Vec::new(),
        })
    }
}

fn decode(
    command: &CommandEnvelope,
    actor: &ActorId,
) -> Result<(ProjectId, PrepareIntegrationPayload), StoreError> {
    if command.command_type != COMMAND
        || command.expected_revision != Revision::INITIAL
        || command.aggregate_id.is_nil()
        || command
            .actor_ref
            .as_deref()
            .is_some_and(|claim| claim != actor.as_str())
    {
        return Err(invalid("enveloppe de préparation Git incohérente"));
    }
    let project = command
        .project_id
        .ok_or_else(|| invalid("projet requis"))?;
    let payload: PrepareIntegrationPayload =
        serde_json::from_value(Value::Object(command.payload.clone()))
            .map_err(|_| invalid("payload PrepareIntegration invalide"))?;
    if payload.strategy != IntegrationStrategy::FfOnly || !payload.required_validation_ids.is_empty()
    {
        return Err(refused(
            "profil de préparation fast-forward sans validation requis",
        ));
    }
    if payload.repo_id.trim().is_empty()
        || payload.policy_version.trim().is_empty()
        || payload.target_ref.len() > 512
        || !is_worktree_branch_ref(&payload.target_ref)
        || payload.source_oid.is_null()
        || payload.expected_target_oid.is_null()
        || payload.source_oid.format != payload.expected_target_oid.format
    {
        return Err(invalid("coordonnées Git invalides"));
    }
    Ok((project, payload))
}

fn classify(
    conn: &Connection,
    daemon: &DaemonStateRow,
    actor: &ActorId,
    command: &CommandEnvelope,
    digest: Sha256Digest,
) -> Result<Option<CommandReceipt>, StoreError> {
    if let Some(receipt) = classify_command_replay(conn, daemon, actor, command, digest)? {
        return Ok(Some(receipt));
    }
    let existing: Option<String> = conn
        .query_row(
            "SELECT reservation_json FROM integration_preparations
             WHERE actor_id=?1 AND command_id=?2",
            params![actor.as_str(), command.command_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(existing) = existing {
        let record: Reservation = serde_json::from_str(&existing)?;
        if record.command_digest != digest
            || record.fence.authority_generation != daemon.authority_generation
        {
            return Err(StoreError::IdempotencyConflict {
                command_id: command.command_id,
            });
        }
        return Err(StoreError::ActionOutcomeUnknown {
            action_id: record.action,
            detail: "préparation interrompue ou en cours, à réconcilier".to_owned(),
        });
    }
    Ok(None)
}

/// Preserve the shared idempotency key while a preparation is between reservation and receipt.
pub(crate) fn require_unreserved_command_key(
    conn: &Connection,
    actor: &ActorId,
    command: &CommandEnvelope,
) -> Result<(), StoreError> {
    if command.command_type == COMMAND {
        // The preparation producer compares its exact command digest before resuming.
        return Ok(());
    }
    let reserved: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM integration_preparations
         WHERE actor_id=?1 AND command_id=?2)",
        params![actor.as_str(), command.command_id.to_string()],
        |row| row.get(0),
    )?;
    if reserved {
        return Err(StoreError::IdempotencyConflict {
            command_id: command.command_id,
        });
    }
    Ok(())
}

fn new_reservation(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    data_root: &Path,
    draft: &IntegrationPreparationDraft,
    git: FastForwardGitEvidence,
) -> Result<Reservation, StoreError> {
    let current = Mandate::read(tx, daemon, now, draft.mandate.project, &draft.actor, &draft.payload)?;
    if current != draft.mandate
        || current.pinned_inputs(tx, config, draft.command.command_id, &draft.payload)?
            != draft.schema_and_inputs
    {
        return Err(refused(
            "mandat d’intégration changé pendant l’observation Git",
        ));
    }
    let occupied: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM integration_preparations WHERE attempt_id=?1)",
        [draft.command.aggregate_id.to_string()],
        |row| row.get(0),
    )?;
    if occupied {
        return Err(invalid("identité de préparation déjà réservée"));
    }
    let ids = config.id_generator.as_ref();
    let worktree_id = ids.new_uuid();
    let worktree = data_root.join("worktrees").join(worktree_id.to_string());
    if worktree.starts_with(Path::new(&current.repository)) || worktree.to_str().is_none() {
        return Err(refused(
            "le worktree géré doit être hors du dépôt source et représentable",
        ));
    }
    let deadline = TimestampMs::new(now.as_i64().saturating_add(60_000)).min(current.deadline);
    Ok(Reservation {
        attempt: draft.command.aggregate_id,
        command_id: draft.command.command_id,
        command_digest: draft.command_digest,
        actor: draft.actor.clone(),
        mandate: current,
        payload: draft.payload.clone(),
        git,
        worktree_id,
        worktree,
        candidate: ids.new_uuid(),
        action: ActionId::from_uuid(ids.new_uuid()),
        fence: LineageFence::new(daemon.authority_generation, daemon.daemon_epoch, Fence::ZERO),
        deadline,
    })
}

fn insert_reservation(
    tx: &Transaction<'_>,
    now: TimestampMs,
    record: &Reservation,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO worktrees (worktree_id,project_id,repo_id,canonical_path,state,revision,created_at_ms)
         VALUES (?1,?2,?3,?4,'requested',1,?5)",
        params![
            record.worktree_id.to_string(), record.mandate.project.to_string(),
            record.payload.repo_id, record.worktree.to_str(), now.as_i64(),
        ],
    )?;
    tx.execute(
        "INSERT INTO integration_preparations (attempt_id,actor_id,command_id,action_id,worktree_id,reservation_json)
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![
            record.attempt.to_string(), record.actor.as_str(), record.command_id.to_string(),
            record.action.to_string(), record.worktree_id.to_string(), serde_json::to_string(record)?,
        ],
    )?;
    Ok(())
}

impl Reservation {
    fn result_ref(&self) -> String {
        format!("integration-candidate:{}", self.candidate)
    }

    fn observation(&self, dispatch: DispatchId) -> Value {
        json!({
            "action_id": self.action,
            "dispatch_id": dispatch,
            "worktree_id": self.worktree_id,
            "worktree_path": self.worktree,
            "detached_head": self.payload.source_oid,
            "target_oid": self.payload.expected_target_oid,
            "git_profile_digest": self.git.profile_digest,
        })
    }

    fn read_pending(conn: &Connection, action: ActionId) -> Result<Self, StoreError> {
        let json: String = conn.query_row(
            "SELECT p.reservation_json FROM integration_preparations p
             JOIN worktrees w USING (worktree_id)
             WHERE p.action_id=?1 AND p.observation_json IS NULL
               AND w.state='requested' AND w.revision=1
               AND w.project_id=json_extract(p.reservation_json,'$.mandate.project')
               AND w.repo_id=json_extract(p.reservation_json,'$.payload.repo_id')
               AND w.canonical_path=json_extract(p.reservation_json,'$.worktree')",
            [action.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| refused("aucune préparation de worktree réservée"))?;
        Ok(serde_json::from_str(&json)?)
    }

    fn require_current(
        &self,
        conn: &Connection,
        daemon: &DaemonStateRow,
        now: TimestampMs,
    ) -> Result<(), StoreError> {
        ready(daemon)?;
        if self.fence.authority_generation != daemon.authority_generation
            || self.fence.epoch != daemon.daemon_epoch
            || now >= self.deadline
        {
            return Err(StoreError::StaleFence {
                message: "la réservation de préparation Git a expiré ou changé d’époque".into(),
            });
        }
        let current = Mandate::read(conn, daemon, now, self.mandate.project, &self.actor, &self.payload)?;
        if current != self.mandate {
            return Err(refused("le mandat de préparation a changé"));
        }
        Ok(())
    }

    fn require_pending(
        &self,
        conn: &Connection,
        daemon: &DaemonStateRow,
        now: TimestampMs,
    ) -> Result<(), StoreError> {
        if Self::read_pending(conn, self.action)? != *self {
            return Err(invalid("la réservation de préparation a changé"));
        }
        self.require_current(conn, daemon, now)
    }

    fn require_pinned_inputs(
        &self,
        conn: &Connection,
        config: &StoreConfig,
    ) -> Result<(), StoreError> {
        self.mandate
            .pinned_inputs(conn, config, self.command_id, &self.payload)?;
        Ok(())
    }
}

pub(crate) fn validate_broker_intent(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    intent: &BrokerIntent,
) -> Result<(), StoreError> {
    if intent.manifest.get("verb").and_then(Value::as_str)
        != Some(PREPARE_INTEGRATION_WORKTREE_VERB)
    {
        return Ok(());
    }
    let record = Reservation::read_pending(tx, intent.action_id)?;
    let expected_resources = json!([
        {"kind": "path", "value": record.mandate.repository},
        {"kind": "path", "value": record.worktree},
    ]);
    if intent.project_id != Some(record.mandate.project)
        || intent.principal_id != record.mandate.principal
        || intent.cause != (BrokerCause::Event { event_id: record.mandate.cause })
        || intent.scope_revision != record.mandate.project_revision
        || intent.policy_revision != record.mandate.policy_revision
        || intent.lineage_fence != record.fence
        || intent.action_deadline != record.deadline
        || intent.payload_digest != canonical_sha256(&record)?
        || intent.manifest.get("resource_refs") != Some(&expected_resources)
        || intent.manifest.get("effects_class").and_then(Value::as_str) != Some("git_local_write")
    {
        return Err(refused(
            "intention broker divergente de la réservation Git",
        ));
    }
    record.require_current(tx, daemon, now)
}

pub(crate) fn validate_command(req: &CommitCommandRequest) -> Result<(), StoreError> {
    let CommandMutation::CompleteIntegrationPreparation(prepared) = &req.mutation else {
        return if req.envelope.command_type == COMMAND {
            Err(invalid("PrepareIntegration requiert une préparation observée"))
        } else {
            Ok(())
        };
    };
    let record = &prepared.record;
    if req.envelope.command_type != COMMAND
        || req.envelope.aggregate_id != record.attempt
        || req.envelope.command_id != record.command_id
        || req.actor_id != record.actor
        || compute_command_digest_v2(&req.envelope)? != record.command_digest
        || req.target_aggregate != AggregateKind::IntegrationAttempt
        || req.receipt_state != ReceiptState::Completed
        || req.result_ref.as_deref() != Some(record.result_ref().as_str())
        || req.operation_id.is_some()
        || req.retention_days_override.is_some()
        || req.fence_assertion.is_some()
        || !req.events.is_empty()
        || !req.capacity_reservations.is_empty()
        || !req.budget_reservations.is_empty()
    {
        return Err(invalid("identité de préparation Git divergente"));
    }
    Ok(())
}

pub(crate) fn commit_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    prepared: &CompletedIntegrationPreparation,
) -> Result<EventAppendSpec, StoreError> {
    let record = &prepared.record;
    record.require_pending(tx, daemon, now)?;
    record.require_pinned_inputs(tx, config)?;
    let observation = record.observation(prepared.dispatch);
    verify_observation(tx, record, prepared.dispatch, canonical_sha256(&observation)?)?;
    let input = PreparedIntegrationCandidateInput {
        project_id: record.mandate.project,
        expected_project_revision: record.mandate.project_revision,
        repo_id: record.payload.repo_id.clone(),
        target: DirectIntegrationTarget {
            ref_name: record.payload.target_ref.clone(),
            precondition: IntegrationTargetPrecondition::ObservedOid(
                record.payload.expected_target_oid.clone(),
            ),
            git_profile_digest: record.git.profile_digest,
        },
        source_oid: record.payload.source_oid.clone(),
        new_oid: record.payload.source_oid.clone(),
    };
    let candidate = record_candidate_with_id_tx(tx, input, || {
        IntegrationCandidateId::from_uuid(record.candidate)
    })?;
    tx.execute(
        "UPDATE worktrees SET state='active',revision=2 WHERE worktree_id=?1 AND state='requested'",
        [record.worktree_id.to_string()],
    )?;
    tx.execute(
        "UPDATE integration_preparations SET observation_json=?1 WHERE attempt_id=?2",
        params![serde_json::to_string(&observation)?, record.attempt.to_string()],
    )?;
    let payload = json!({
        "candidate_id": candidate.candidate_id.to_string(),
        "worktree_id": record.worktree_id,
        "mission_id": record.payload.mission_id,
        "workflow_run_id": record.payload.workflow_run_id,
        "repo_id": record.payload.repo_id,
        "strategy": record.payload.strategy,
        "target_ref": record.payload.target_ref,
        "old_oid": record.payload.expected_target_oid,
        "source_oid": record.payload.source_oid,
        "new_oid": candidate.new_oid,
        "parents": record.git.parents,
        "validation_digest": canonical_sha256(&record.payload.required_validation_ids)?,
        "git_profile_digest": record.git.profile_digest,
        "policy_version": record.payload.policy_version,
        "dispatch_id": prepared.dispatch,
    });
    Ok(EventAppendSpec {
        event_type: "IntegrationPrepared".to_owned(),
        aggregate_type: AggregateKind::IntegrationAttempt,
        aggregate_id: record.attempt,
        aggregate_revision: Revision::new(1),
        project_id: Some(record.mandate.project),
        correlation_id: record.command_id.as_uuid(),
        causation_kind: EventCausationKind::Command,
        causation_id: None,
        payload: serde_json::from_value(payload)?,
        sensitivity: Sensitivity::Project,
        outbox_destinations: vec!["clients".to_owned()],
    })
}

fn verify_observation(
    conn: &Connection,
    record: &Reservation,
    dispatch: DispatchId,
    digest: Sha256Digest,
) -> Result<(), StoreError> {
    let (encoded, retained_digest): (String, String) = conn.query_row(
        "SELECT p.phase_json,p.phase_digest FROM broker_phase_records p
         JOIN actions a ON a.action_id=p.action_id
         JOIN broker_dispatches d ON d.action_id=p.action_id AND d.evaluation_id=p.evaluation_id
         WHERE p.action_id=?1 AND d.dispatch_id=?2 AND p.phase_key LIKE 'observation:%'
           AND a.state='observed_success' AND p.action_revision=a.revision",
        params![record.action.to_string(), dispatch.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()?
    .ok_or_else(|| StoreError::EvidenceUnavailable("observation Git durable absente".to_owned()))?;
    let mut evidence: Value = serde_json::from_str(&encoded)?;
    if canonical_sha256(&evidence)?.as_prefixed_str() != retained_digest {
        return Err(StoreError::EvidenceUnavailable(
            "empreinte du journal Git divergente".to_owned(),
        ));
    }
    let phase = evidence
        .as_object_mut()
        .and_then(|entry| entry.remove("phase"))
        .ok_or_else(|| {
            StoreError::EvidenceUnavailable("phase d’observation Git absente".to_owned())
        })?;
    match serde_json::from_value::<BrokerPhase>(phase)? {
        BrokerPhase::Observation {
            receipt,
            cause: BrokerObservationCause::Execution,
            ..
        } if receipt.action_id == record.action
            && receipt.dispatch_id == dispatch
            && receipt.state == ActionState::ObservedSuccess
            && receipt.output_digest == Some(digest) =>
        {
            Ok(())
        }
        _ => Err(StoreError::EvidenceUnavailable(
            "observation Git divergente".to_owned(),
        )),
    }
}

fn ready(daemon: &DaemonStateRow) -> Result<(), StoreError> {
    if daemon.mode == DaemonMode::Ready {
        Ok(())
    } else {
        Err(StoreError::RecoveryInProgress(
            "daemon indisponible pour la préparation Git".to_owned(),
        ))
    }
}

fn invalid(message: &str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: message.to_owned(),
    }
}

fn refused(message: &str) -> StoreError {
    StoreError::CapabilityDenied {
        reason: ReasonCode::PolicyRefused,
        message: message.to_owned(),
    }
}
