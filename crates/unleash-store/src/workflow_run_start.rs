// SPDX-License-Identifier: Apache-2.0
//! Start an operational run from its retained plan.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{
    DaemonEpoch, DaemonMode, ReplayWorkerId, Revision, RunEvent, RunId, Sha256Digest, StepId,
    TaskId, TimestampMs, transition_run,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, EventCausationKind, ReceiptState, Sensitivity,
    compute_command_digest_v2,
};

use crate::{
    AggregateKind, CallerAuthority, CommandMutation, CommitCommandRequest, CommitOutcome,
    DaemonStateRow, EventAppendSpec, StoreConfig, StoreError, UnleashStore,
    WorkflowTaskActivationPlan,
    commands::{
        classify_command_replay, ensure_scope_not_frozen_tx, parse_run_state,
        read_daemon_state_conn,
    },
    policies_secrets::{SubjectKind, ensure_subject_not_blocked_tx, require_human_decider},
    workflow_activation::{insert_ready_task, node_activated_event},
    workflow_run_plan::{
        self, EntryContractVerdict, EntryMechanicalReplay, EntryTask, RunEntry, RunEntryKind,
        RunManifestTarget, RunPlan, invalid, require_agent_task_allowed,
    },
};

pub(crate) const COMMAND: &str = "StartRun";

/// Exact documents for the trusted input evaluator wired by the daemon.
#[derive(Clone, Copy)]
pub struct WorkflowEntryContract<'a> {
    /// Registry coordinates of the contract in the retained plan.
    pub contract: &'a crate::WorkflowValidationRegistryEntry,
    /// Skill document from the retained entry skill pin.
    pub skill: &'a Value,
    /// Contract profile from the retained contract pin.
    pub profile: &'a Value,
    /// Inputs of the initial task in the retained workflow definition.
    pub inputs: &'a Value,
}

/// Evidence that one pinned input rule ran and passed.
#[derive(Debug, Clone)]
pub struct WorkflowEntryRulePass {
    /// Rule identifier in the published contract.
    pub rule_id: String,
    /// Canonical hash of the published rule.
    pub rule_sha256: Sha256Digest,
    /// Versioned catalogue's validator identifier.
    pub validator: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StoredRun {
    mission: String,
    version: String,
    definition: Sha256Digest,
    bundle: Sha256Digest,
    revision: Revision,
    mission_revision: Revision,
    project_revision: Revision,
    state: unleash_domain::RunState,
    prepared_at_ms: i64,
}

/// Captured workflow inputs for a revision-checked start transaction.
#[derive(Debug, Clone)]
pub struct PreparedRunStart {
    caller: CallerAuthority,
    epoch: DaemonEpoch,
    digest: Sha256Digest,
    run: StoredRun,
    plan: RunPlan,
    entry: RunEntry,
}

impl UnleashStore {
    /// Start a prepared operational workflow and apply its initial transition.
    ///
    /// The client supplies the run coordinate. The retained definition selects
    /// the first ready task or terminates the run on a root failure.
    /// # Errors
    /// Refuses invalid or stale commands, missing evidence, unavailable scopes
    /// and workflows whose entry needs a different reducer decision, exceeds the
    /// activation budget or activates an agent task under `model_policy=forbidden`.
    pub fn start_prepared_workflow_run(
        &self,
        envelope: CommandEnvelope,
        caller: CallerAuthority,
    ) -> Result<CommitOutcome, StoreError> {
        self.start_prepared_workflow_run_with_contract(envelope, caller, |_| {
            Err(StoreError::EvidenceUnavailable(
                "entry contract evaluator unavailable".to_owned(),
            ))
        })
        .map(|(outcome, _)| outcome)
    }

    /// Internal daemon port for starting a run and evaluating any pinned entry rules.
    /// The evaluator runs on the retained documents before admission to the writer.
    /// Returns the outcome and its committed event count for delivery to subscribers.
    /// # Errors
    /// Refuses a stale start, unavailable documents or an entry rule without a pass.
    pub fn start_prepared_workflow_run_with_contract(
        &self,
        mut envelope: CommandEnvelope,
        caller: CallerAuthority,
        evaluate: impl FnOnce(
            WorkflowEntryContract<'_>,
        ) -> Result<Vec<WorkflowEntryRulePass>, StoreError>,
    ) -> Result<(CommitOutcome, usize), StoreError> {
        require_human_decider(&caller, COMMAND)?;
        envelope
            .actor_ref
            .get_or_insert_with(|| caller.actor_id.to_string());
        check_envelope(&envelope, &caller)?;
        let digest = compute_command_digest_v2(&envelope)?;
        let replay = || self.read_snapshot(|conn, _| replay(conn, &envelope, &caller, digest));
        if let Some(receipt) = replay()? {
            return Ok((CommitOutcome::IdempotentReplay(receipt), 0));
        }
        let prepared = self.read_snapshot(|conn, _| {
            prepare_start(conn, self.config(), &envelope, &caller, digest, evaluate)
        });
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                return replay()?.map_or(Err(error), |receipt| {
                    Ok((CommitOutcome::IdempotentReplay(receipt), 0))
                });
            }
        };
        let has_verdict = matches!(&prepared.entry.kind, RunEntryKind::Task(task) if task.contract_verdict.is_some());
        let outcome = self.commit_command(CommitCommandRequest {
            actor_id: caller.actor_id,
            result_ref: Some(result_ref(&envelope)),
            envelope,
            target_aggregate: AggregateKind::WorkflowRun,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::StartPreparedWorkflowRun(Box::new(prepared)),
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })?;
        let event_count = if matches!(&outcome, CommitOutcome::Committed(_)) {
            2 + usize::from(has_verdict)
        } else {
            0
        };
        Ok((outcome, event_count))
    }
}

fn result_ref(envelope: &CommandEnvelope) -> String {
    format!("workflow-run:{}", envelope.aggregate_id)
}

fn replay(
    conn: &Connection,
    envelope: &CommandEnvelope,
    caller: &CallerAuthority,
    digest: Sha256Digest,
) -> Result<Option<CommandReceipt>, StoreError> {
    let daemon = read_daemon_state_conn(conn)?;
    classify_command_replay(conn, &daemon, &caller.actor_id, envelope, digest)
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StartRunWirePayload {
    #[serde(default)]
    expected_preview_digest: Option<Sha256Digest>,
}

fn parse_start_payload(envelope: &CommandEnvelope) -> Result<StartRunWirePayload, StoreError> {
    if envelope.payload.is_empty() {
        return Ok(StartRunWirePayload::default());
    }
    serde_json::from_value(Value::Object(envelope.payload.clone()))
        .map_err(|_| invalid("invalid operational workflow start envelope"))
}

fn check_envelope(envelope: &CommandEnvelope, caller: &CallerAuthority) -> Result<(), StoreError> {
    let _payload = parse_start_payload(envelope)?;
    if envelope.command_type != COMMAND
        || envelope.aggregate_id.is_nil()
        || envelope.project_id.is_none()
        || envelope.actor_ref.as_deref() != Some(caller.actor_id.as_str())
    {
        return Err(invalid("invalid operational workflow start envelope"));
    }
    Ok(())
}

pub(crate) fn validate_identity(req: &CommitCommandRequest) -> Result<(), StoreError> {
    let CommandMutation::StartPreparedWorkflowRun(start) = &req.mutation else {
        return if req.envelope.command_type == COMMAND {
            Err(invalid("run start requires its verified workflow plan"))
        } else {
            Ok(())
        };
    };
    check_envelope(&req.envelope, &start.caller)?;
    if req.actor_id != start.caller.actor_id
        || compute_command_digest_v2(&req.envelope)? != start.digest
        || req.target_aggregate != AggregateKind::WorkflowRun
        || req.receipt_state != ReceiptState::Completed
        || req.result_ref.as_deref() != Some(result_ref(&req.envelope).as_str())
        || req.operation_id.is_some()
        || req.retention_days_override.is_some()
        || req.fence_assertion.is_some()
        || !req.events.is_empty()
        || !req.capacity_reservations.is_empty()
        || !req.budget_reservations.is_empty()
    {
        return Err(invalid("inconsistent prepared run start"));
    }
    Ok(())
}

fn read_run(
    conn: &Connection,
    daemon: &DaemonStateRow,
    envelope: &CommandEnvelope,
    caller: &CallerAuthority,
) -> Result<StoredRun, StoreError> {
    if daemon.authority_generation != envelope.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: envelope.authority_generation,
            command_id: Some(envelope.command_id),
        });
    }
    if daemon.mode != DaemonMode::Ready {
        return Err(StoreError::RecoveryInProgress(
            "run start requires a ready daemon".to_owned(),
        ));
    }
    let (
        mission,
        version,
        definition,
        bundle,
        run_rev,
        mission_rev,
        project_rev,
        state,
        epoch_start,
    ) = conn
        .query_row(
            "SELECT m.mission_id,r.workflow_version_id,v.content_hash,r.effective_bundle_hash,
                    r.revision,m.revision,p.revision,r.state,r.started_at_ms
               FROM workflow_runs r JOIN missions m ON m.mission_id=r.mission_id
               JOIN projects p ON p.project_id=m.project_id
               JOIN principals u ON u.principal_id=m.owner_user_id
               JOIN workflow_versions v ON v.workflow_version_id=r.workflow_version_id
              WHERE r.run_id=?1 AND m.project_id=?2 AND p.state='active'
                AND m.state IN ('ready','active') AND m.owner_kind='user'
                AND u.actor_id=?3 AND u.principal_kind='user' AND u.state='active'
                AND r.purpose='operational'",
            params![
                envelope.aggregate_id.to_string(),
                envelope.project_id.map(|id| id.to_string()),
                caller.actor_id.as_str(),
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, String>(7)?,
                    row.get(8)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::NotFound(
                "operational workflow unavailable for this project and owner".to_owned(),
            )
        })?;
    let revision = decode_revision(run_rev)?;
    require_revision(envelope, revision, envelope.expected_revision)?;
    let state = parse_run_state(&state)?;
    transition_run(state, RunEvent::StartRun)?;
    Ok(StoredRun {
        mission,
        version,
        definition: workflow_run_plan::parse_hash(&definition)?,
        bundle: workflow_run_plan::parse_hash(&bundle)?,
        revision,
        mission_revision: decode_revision(mission_rev)?,
        project_revision: decode_revision(project_rev)?,
        state,
        prepared_at_ms: epoch_start,
    })
}

fn decode_revision(value: i64) -> Result<Revision, StoreError> {
    u64::try_from(value)
        .map(Revision::new)
        .map_err(|_| StoreError::InvariantViolation("negative workflow start revision".to_owned()))
}

fn require_revision(
    envelope: &CommandEnvelope,
    current: Revision,
    expected: Revision,
) -> Result<(), StoreError> {
    if current != expected {
        return Err(StoreError::RevisionConflict {
            current_revision: current,
            expected_revision: expected,
            command_id: Some(envelope.command_id),
        });
    }
    Ok(())
}

fn prepare_start(
    conn: &Connection,
    config: &StoreConfig,
    envelope: &CommandEnvelope,
    caller: &CallerAuthority,
    digest: Sha256Digest,
    evaluate: impl FnOnce(WorkflowEntryContract<'_>) -> Result<Vec<WorkflowEntryRulePass>, StoreError>,
) -> Result<PreparedRunStart, StoreError> {
    let daemon = read_daemon_state_conn(conn)?;
    let run = read_run(conn, &daemon, envelope, caller)?;
    let project = envelope
        .project_id
        .ok_or_else(|| invalid("run project required"))?;
    let plan = workflow_run_plan::load_run_manifest(
        conn,
        config,
        &RunManifestTarget {
            run: RunId::from_uuid(envelope.aggregate_id),
            mission: &run.mission,
            version: &run.version,
            definition_hash: run.definition,
            bundle_hash: run.bundle,
        },
    )?;
    require_revision(envelope, run.mission_revision, plan.mission_revision)?;
    plan.require_current_project_scopes(project, run.project_revision, envelope.command_id)?;
    let start_payload = parse_start_payload(envelope)?;
    if let Some(expected_preview) = start_payload.expected_preview_digest {
        let auto_meta = plan.automation.as_ref().map(|a| {
            crate::workflow_run_projection::AutomationRunMetadataProjection {
                automation_version_id: a.automation_version_id.clone(),
                data_revision_id: a.data_revision_id.clone(),
                automation_mode: a.automation_mode.clone(),
                model_policy: a.model_policy.clone(),
                driver_manifest_hash: a.driver_manifest_hash,
            }
        });
        let actual_preview = crate::workflow_run_projection::compute_run_preview_digest(
            &run.version,
            run.definition,
            run.bundle,
            auto_meta.as_ref(),
        )?;
        if expected_preview != actual_preview {
            return Err(StoreError::ContractViolation {
                reason: None,
                message: format!(
                    "expected_preview_digest ({expected_preview}) diverge de l'aperçu préparé du run ({actual_preview})"
                ),
            });
        }
    }
    let entry = plan.start_entry(
        conn,
        config,
        project,
        RunId::from_uuid(envelope.aggregate_id),
        evaluate,
    )?;
    Ok(PreparedRunStart {
        caller: caller.clone(),
        epoch: daemon.daemon_epoch,
        digest,
        run,
        plan,
        entry,
    })
}

pub(crate) fn commit_tx(
    tx: &Transaction<'_>,
    (config, daemon, now): (&StoreConfig, &DaemonStateRow, TimestampMs),
    envelope: &CommandEnvelope,
    prepared: &PreparedRunStart,
    events: &mut Vec<EventAppendSpec>,
) -> Result<Revision, StoreError> {
    if prepared.epoch != daemon.daemon_epoch {
        return Err(StoreError::StaleFence {
            message: "run start crosses daemon epochs".to_owned(),
        });
    }
    let run = read_run(tx, daemon, envelope, &prepared.caller)?;
    let id = RunId::from_uuid(envelope.aggregate_id);
    let project = envelope
        .project_id
        .ok_or_else(|| invalid("run project required"))?;
    require_revision(
        envelope,
        run.mission_revision,
        prepared.plan.mission_revision,
    )?;
    prepared.plan.require_current_project_scopes(
        project,
        run.project_revision,
        envelope.command_id,
    )?;
    if run != prepared.run {
        return Err(StoreError::EvidenceUnavailable(
            "run coordinates changed before start".to_owned(),
        ));
    }
    match &prepared.entry.kind {
        RunEntryKind::Task(task) => {
            ensure_scope_not_frozen_tx(
                tx,
                Some(project),
                Some(task.scope.scope_id.as_str()),
                Some(id),
            )?;
        }
        RunEntryKind::MechanicalReplay(mech) => {
            ensure_scope_not_frozen_tx(tx, Some(project), None, Some(id))?;
            for scope_id in &mech.scope_ids {
                ensure_scope_not_frozen_tx(tx, Some(project), Some(scope_id.as_str()), Some(id))?;
            }
        }
        RunEntryKind::Fail { .. } => {
            ensure_scope_not_frozen_tx(tx, Some(project), None, Some(id))?;
        }
    }
    ensure_subject_not_blocked_tx(
        tx,
        SubjectKind::Actor,
        prepared.caller.actor_id.as_str(),
        Some(project),
    )?;
    workflow_run_plan::require_run_manifest(tx, &id.to_string(), run.bundle)?;
    prepared.plan.revalidate_start(tx)?;
    if let RunEntryKind::Task(task) = &prepared.entry.kind
        && let Some(verdict) = &task.contract_verdict
    {
        verdict.revalidate_pin(tx, project)?;
    }
    prepared.plan.revalidate_late_bindings(tx, config, id)?;
    record_start(tx, (config, daemon, now), envelope, prepared, events)
}

fn record_start(
    tx: &Transaction<'_>,
    (config, daemon, now): (&StoreConfig, &DaemonStateRow, TimestampMs),
    envelope: &CommandEnvelope,
    start: &PreparedRunStart,
    events: &mut Vec<EventAppendSpec>,
) -> Result<Revision, StoreError> {
    let run = &start.run;
    let id = RunId::from_uuid(envelope.aggregate_id);
    if now.as_i64() < run.prepared_at_ms {
        return Err(StoreError::EvidenceUnavailable(
            "run start clock precedes preparation".to_owned(),
        ));
    }
    let running = transition_run(run.state, RunEvent::StartRun)?;
    let revision_i64 = i64::try_from(run.revision.as_u64())
        .ok()
        .and_then(|value| value.checked_add(1))
        .ok_or_else(|| {
            StoreError::InvariantViolation("workflow run revision overflow".to_owned())
        })?;
    let revision = decode_revision(revision_i64)?;
    let entry = &start.entry;
    if entry.activations > entry.max_step_activations {
        return Err(StoreError::WorkflowActivationBudgetExhausted);
    }
    // REQ-WF-002: a root fail closes locally in the start transaction.
    let (next, ended_at) = match &entry.kind {
        RunEntryKind::Task(task) => {
            // REQ-MODEL-018: the writer decides on the policy of the engaged definition
            // (INV-018) before the first write of the start.
            require_agent_task_allowed(task.model_policy, &task.node_id)?;
            (running, None)
        }
        RunEntryKind::MechanicalReplay(_) => (running, None),
        RunEntryKind::Fail { .. } => (
            transition_run(
                running,
                RunEvent::UnhandledFailure {
                    activities_closed: true,
                },
            )?,
            Some(now.as_i64()),
        ),
    };
    let due = deadline(now, entry.max_duration_seconds)?;
    persist_started_run_row(
        tx,
        now,
        (id, next, revision, revision_i64, ended_at),
        (entry.max_step_activations, entry.activations),
    )?;
    events.push(run_event(
        "RunStarted",
        envelope,
        revision,
        json!({
            "run_id": id, "workflow_version_id": run.version,
            "definition_hash": run.definition, "effective_bundle_hash": run.bundle,
            "started_at_ms": now, "deadline_at_ms": due, "max_step_activations": entry.max_step_activations,
        }),
    )?);
    let next_event = match &entry.kind {
        RunEntryKind::Task(task) => {
            if let Some(verdict) = &task.contract_verdict {
                events.push(entry_contract_event(
                    envelope,
                    revision,
                    run,
                    &task.node_id,
                    verdict,
                )?);
            }
            record_first_task(tx, (config, now), envelope, start, task, revision, due)?
        }
        RunEntryKind::MechanicalReplay(mech) => record_mechanical_start(
            tx,
            (config, daemon, now),
            envelope,
            start,
            mech,
            revision,
            due,
        )?,
        RunEntryKind::Fail {
            node_id,
            code,
            message,
        } => run_event(
            "RunTerminated",
            envelope,
            revision,
            json!({
                "run_id": id, "workflow_version_id": run.version,
                "definition_hash": run.definition, "effective_bundle_hash": run.bundle,
                "state": next.to_string(), "ended_at_ms": now,
                "definition_node_id": node_id, "code": code, "message": message,
            }),
        )?,
    };
    events.push(next_event);
    Ok(revision)
}

fn persist_started_run_row(
    tx: &Transaction<'_>,
    now: TimestampMs,
    (id, next, _revision, revision_i64, ended_at): (
        RunId,
        unleash_domain::RunState,
        Revision,
        i64,
        Option<i64>,
    ),
    (max_step_activations, step_activations_used): (u32, u32),
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE workflow_runs
            SET state=?1,revision=?2,started_at_ms=?3,ended_at_ms=COALESCE(?4,ended_at_ms),
                max_step_activations=?5,step_activations_used=?6
          WHERE run_id=?7",
        params![
            next.to_string(),
            revision_i64,
            now.as_i64(),
            ended_at,
            max_step_activations,
            step_activations_used,
            id.to_string(),
        ],
    )?;
    Ok(())
}

fn record_mechanical_start(
    tx: &Transaction<'_>,
    (config, daemon, now): (&StoreConfig, &DaemonStateRow, TimestampMs),
    envelope: &CommandEnvelope,
    start: &PreparedRunStart,
    mech: &EntryMechanicalReplay,
    revision: Revision,
    due: i64,
) -> Result<EventAppendSpec, StoreError> {
    let run = &start.run;
    let id = RunId::from_uuid(envelope.aggregate_id);
    let step_id = StepId::from_uuid(config.id_generator.new_uuid());
    let replay_worker_id = ReplayWorkerId::from_uuid(config.id_generator.new_uuid());
    let run_str = id.to_string();
    let step_str = step_id.to_string();
    let worker_str = replay_worker_id.to_string();
    tx.execute(
        "INSERT INTO step_instances
          (step_id,run_id,iteration_id,definition_node_id,iteration_vector,step_attempt,state,revision)
         VALUES (?1,?2,NULL,?3,'[]',1,'ready',1)",
        params![step_str, run_str, mech.node_id],
    )?;
    if mech.has_for_each {
        let item_count = i64::try_from(mech.item_count).map_err(|_| {
            StoreError::InvariantViolation("for_each item_count exceeds SQLite range".to_owned())
        })?;
        tx.execute(
            "INSERT INTO for_each_cursors
              (step_id,run_id,data_digest,item_count,next_index,batch_start,phase,item_results_ref,revision)
             VALUES (?1,?2,?3,?4,0,0,'body',NULL,1)",
            params![
                step_str,
                run_str,
                mech.data_digest.as_prefixed_str(),
                item_count
            ],
        )?;
    }
    let epoch_i64 = i64::try_from(daemon.daemon_epoch.as_u64()).map_err(|_| {
        StoreError::InvariantViolation("daemon_epoch exceeds SQLite range".to_owned())
    })?;
    tx.execute(
        "INSERT INTO replay_workers
          (replay_worker_id,run_id,step_id,attempt_ordinal,authority_generation,daemon_epoch,
           fence,state,admission_class,revision,queued_at_ms)
         VALUES (?1,?2,?3,1,?4,?5,0,'queued','work',1,?6)",
        params![
            worker_str,
            run_str,
            step_str,
            daemon.authority_generation.to_string(),
            epoch_i64,
            now.as_i64(),
        ],
    )?;
    // For a non-loop mechanical step, arm `step_timeout` at `min(run_deadline, action_timeout)`
    // so an action with a shorter budget than the run expires on its own timeout.
    // For a `for_each` loop, `action.timeout_seconds` applies per item rather than across
    // all iterations, so the loop step itself is bounded by `run_deadline` (`due`).
    let step_due = if mech.has_for_each {
        due
    } else {
        match mech.timeout_seconds {
            Some(action_secs) => deadline(now, start.entry.max_duration_seconds.min(action_secs))?,
            None => due,
        }
    };
    arm_timer(tx, config, id, None, "run_deadline", due)?;
    arm_timer(tx, config, id, Some(step_id), "step_timeout", step_due)?;
    run_event(
        "NodeActivated",
        envelope,
        revision,
        json!({
            "run_id": id,
            "workflow_version_id": run.version,
            "definition_hash": run.definition,
            "definition_node_id": mech.node_id,
            "step_id": step_id,
            "replay_worker_id": replay_worker_id,
            "iteration_vector": [],
            "step_attempt": 1,
            "state": "ready",
            "mode": "mechanical_replay",
        }),
    )
}

fn entry_contract_event(
    envelope: &CommandEnvelope,
    revision: Revision,
    run: &StoredRun,
    node_id: &str,
    verdict: &EntryContractVerdict,
) -> Result<EventAppendSpec, StoreError> {
    let rule_results: Vec<_> = verdict
        .rule_results
        .iter()
        .map(|rule| {
            json!({
                "rule_id": rule.rule_id,
                "rule_sha256": rule.rule_sha256,
                "validator": rule.validator,
                "status": "pass",
            })
        })
        .collect();
    run_event(
        "ContractEvaluated",
        envelope,
        revision,
        json!({
            "run_id": envelope.aggregate_id,
            "workflow_version_id": run.version,
            "definition_hash": run.definition,
            "effective_bundle_hash": run.bundle,
            "definition_node_id": node_id,
            "evaluated_subject_revision": run.revision,
            "phase": "input",
            "contract_ref": verdict.contract,
            "entry_skill": verdict.skill,
            "input_sha256": verdict.input_sha256,
            "execution_versions": verdict.execution_versions,
            "verdict": "pass",
            "rule_results": rule_results,
        }),
    )
}

fn record_first_task(
    tx: &Transaction<'_>,
    (config, now): (&StoreConfig, TimestampMs),
    envelope: &CommandEnvelope,
    start: &PreparedRunStart,
    entry: &EntryTask,
    revision: Revision,
    due: i64,
) -> Result<EventAppendSpec, StoreError> {
    let run = &start.run;
    let id = RunId::from_uuid(envelope.aggregate_id);
    let task = WorkflowTaskActivationPlan {
        daemon_epoch: start.epoch,
        definition_hash: run.definition,
        effective_bundle_hash: run.bundle,
        definition_node_id: entry.node_id.clone(),
        iteration_id: None,
        step_attempt: 1,
        step_id: StepId::from_uuid(config.id_generator.new_uuid()),
        task_id: TaskId::from_uuid(config.id_generator.new_uuid()),
        contract_version_id: entry.contract_version_id.clone(),
        scope_id: entry.scope.scope_id.clone(),
        scope_revision: entry.scope.scope_revision,
    };
    insert_ready_task(tx, &task, id, &run.mission, "[]")?;
    let step_due = deadline(
        now,
        start.entry.max_duration_seconds.min(entry.timeout_seconds),
    )?;
    arm_timer(tx, config, id, None, "run_deadline", due)?;
    arm_timer(tx, config, id, Some(task.step_id), "step_timeout", step_due)?;
    node_activated_event(envelope, &run.version, revision, &task, &[])
}

fn run_event(
    event_type: &str,
    envelope: &CommandEnvelope,
    revision: Revision,
    payload: Value,
) -> Result<EventAppendSpec, StoreError> {
    Ok(EventAppendSpec {
        event_type: event_type.to_owned(),
        aggregate_type: AggregateKind::WorkflowRun,
        aggregate_id: envelope.aggregate_id,
        aggregate_revision: revision,
        project_id: envelope.project_id,
        correlation_id: envelope.command_id.as_uuid(),
        causation_kind: EventCausationKind::Command,
        causation_id: None,
        payload: serde_json::from_value(payload)?,
        sensitivity: Sensitivity::Project,
        outbox_destinations: vec!["clients".to_owned(), "harness".to_owned()],
    })
}

fn deadline(now: TimestampMs, seconds: u32) -> Result<i64, StoreError> {
    now.as_i64()
        .checked_add(i64::from(seconds) * 1000)
        .ok_or_else(|| invalid("workflow deadline outside the storage range"))
}

fn arm_timer(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    run: RunId,
    step: Option<StepId>,
    kind: &str,
    due_at_ms: i64,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO workflow_timers (timer_id,run_id,step_id,timer_kind,due_at_ms,state,revision)
         VALUES (?1,?2,?3,?4,?5,'armed',1)",
        params![
            config.id_generator.new_uuid().to_string(),
            run.to_string(),
            step.map(|id| id.to_string()),
            kind,
            due_at_ms
        ],
    )?;
    Ok(())
}
