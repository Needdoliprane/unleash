// SPDX-License-Identifier: Apache-2.0
//! Close a single native task and its owning sequence from an observed, normal worker exit.

use std::process::ExitStatus;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{
    AttemptState, GuardTruth, InvocationState, Revision, RunEvent, RunState, Sequence,
    Sha256Digest, StepState, TimestampMs, transition_attempt, transition_invocation_state,
    transition_run,
};
use unleash_protocol::{EventCursor, canonical_sha256};

use super::{
    ATTEMPT_OWNER, OUTPUT_FIELD, WorkerLaunchPreparation, WorkerProcessObservation,
    WorkflowOutputVerdict, append_causal_event, integer, output_unavailable, read_output_contract,
    require_current_start, running_run_revision, stale, unsigned,
};
use crate::admission::worker::workflow_task::WorkerOutputContract;
use crate::admission::worker::{MAX_WIRE_INTEGER, WorkerWorkflowTask, continuation, workflow_task};
use crate::budgets::tx_release_capacity_reservation_verified;
use crate::commands::{DaemonStateRow, read_daemon_state_tx};
use crate::leases::tx_release_lease;
use crate::workflow_run_plan::require_reference;
use crate::{AggregateKind, StoreConfig, StoreError, UnleashStore, WriteCriticality};

struct Completion {
    start: EventCursor,
    verdict: EventCursor,
    output: Sha256Digest,
    exit_code: i32,
    identity: WorkerProcessObservation,
    preparation: WorkerLaunchPreparation,
}

#[derive(PartialEq, Eq)]
struct RecordedVerdict {
    outcome: WorkflowOutputVerdict,
    run_revision: Revision,
}

impl RecordedVerdict {
    fn require_run_revision(&self, observed: Option<Revision>) -> Result<(), StoreError> {
        let current_revision = observed.ok_or_else(stale)?;
        if current_revision != self.run_revision {
            return Err(StoreError::RevisionConflict {
                current_revision,
                expected_revision: self.run_revision,
                command_id: None,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Decision {
    step: StepState,
    run: RunState,
    reason: Option<&'static str>,
}

impl Decision {
    fn from_verdict(
        verdict: WorkflowOutputVerdict,
        guard: impl FnOnce() -> Result<GuardTruth, StoreError>,
    ) -> Result<Self, StoreError> {
        let (step, event, reason) = match verdict {
            WorkflowOutputVerdict::Pass => {
                let done = guard()?;
                let reason = match done {
                    GuardTruth::True => None,
                    GuardTruth::False => Some("DONE_NOT_MET"),
                    GuardTruth::Unknown => Some("GUARD_UNKNOWN"),
                };
                (StepState::Succeeded, RunEvent::BodyClosed { done }, reason)
            }
            WorkflowOutputVerdict::Fail | WorkflowOutputVerdict::UnknownFailed => (
                StepState::Failed,
                RunEvent::UnhandledFailure {
                    activities_closed: true,
                },
                Some("CONTRACT_VIOLATION"),
            ),
            WorkflowOutputVerdict::UnknownBlocked => (
                StepState::WaitingEvidence,
                RunEvent::NeedEvidence,
                Some("EVIDENCE_UNAVAILABLE"),
            ),
        };
        Ok(Self {
            step,
            run: transition_run(RunState::Running, event)?,
            reason,
        })
    }
}

impl UnleashStore {
    /// Apply the persisted completion verdict after the daemon waited for the exact owned child.
    /// The harness evaluates the pinned guard on the verified output only for a passing task.
    ///
    /// # Errors
    /// Refuses a nonzero exit, stale ownership, a changed binding or an unresolved activity.
    /// A new completion requires the run revision recorded by the output verdict to remain current.
    pub fn finish_native_sequence(
        &self,
        preparation: WorkerLaunchPreparation,
        (start, identity): (EventCursor, WorkerProcessObservation),
        (verdict, output): (EventCursor, Sha256Digest),
        exit: ExitStatus,
        guard: impl FnOnce(&Value, &[u8]) -> Result<GuardTruth, StoreError>,
    ) -> Result<EventCursor, StoreError> {
        let exit_code = exit
            .code()
            .filter(|code| *code == 0)
            .ok_or_else(output_unavailable)?;
        if start.stream_id != verdict.stream_id || start.sequence >= verdict.sequence {
            return Err(output_unavailable());
        }
        let finish = Completion {
            start,
            verdict,
            output,
            exit_code,
            identity,
            preparation,
        };
        let task = finish
            .preparation
            .workflow_task()
            .ok_or_else(output_unavailable)?;
        let definition = task
            .native_sequence_definition()
            .ok_or_else(output_unavailable)?;
        let (candidate, binding, contract, recorded, evaluated_revision) =
            self.read_snapshot(|conn, _| {
                let (candidate, binding, contract) =
                    read_output_contract(conn, self.config(), &finish.preparation, output)?;
                let recorded = finish.read_verdict(conn, task, &contract)?;
                let revision = running_run_revision(conn, task.run_id())?;
                Ok((candidate, binding, contract, recorded, revision))
            })?;
        let decision = Decision::from_verdict(recorded.outcome, || guard(definition, &candidate))?;
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            let preparation = &finish.preparation;
            let task = preparation.workflow_task().ok_or_else(output_unavailable)?;
            let lease = &preparation.admission.lease;
            crate::admission::check_incarnation(
                &daemon,
                lease.authority_generation,
                lease.daemon_epoch,
            )?;
            if daemon.stream_id != verdict.stream_id
                || finish.read_verdict(tx, task, &contract)? != recorded
            {
                return Err(stale());
            }
            let (running, _) = continuation::revisions(preparation.prepared_revision)?;
            if continuation::start_project(tx, preparation, start, &finish.identity, running)?
                != Some(contract.project)
            {
                return Err(stale());
            }
            // The same causal chain can already be committed even when the run is terminal.
            if let Some(committed) = finish.replay(tx, task, decision)? {
                return Ok(committed);
            }
            let (_, project) =
                require_current_start(tx, &daemon, preparation, start, &finish.identity)?;
            if project != Some(contract.project)
                || workflow_task::read_binding(tx, preparation.invocation_id)?.as_ref()
                    != Some(&binding)
            {
                return Err(stale());
            }
            binding.require_output_contract_pins(tx, task, &contract)?;
            require_reference(
                tx,
                ATTEMPT_OWNER,
                &preparation.attempt_id.to_string(),
                OUTPUT_FIELD,
                output,
            )?;
            require_quiescent_sequence(tx, task, preparation, now)?;
            if config
                .clock_uncertain
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err(output_unavailable());
            }
            recorded.require_run_revision(running_run_revision(tx, task.run_id())?)?;
            recorded.require_run_revision(evaluated_revision)?;
            finish.commit(
                tx,
                (&config, &daemon, now),
                task,
                &contract,
                decision,
                recorded.run_revision,
            )
        })
    }
}

impl Completion {
    fn read_verdict(
        &self,
        conn: &Connection,
        task: &WorkerWorkflowTask,
        contract: &WorkerOutputContract,
    ) -> Result<RecordedVerdict, StoreError> {
        let (encoded, hash, run_revision): (String, String, i64) = conn.query_row(
            "SELECT v.payload_json,v.payload_hash,v.aggregate_revision FROM events v
             JOIN events s ON s.event_id=v.causation_id
             WHERE v.stream_id=?1 AND s.stream_id=v.stream_id AND s.sequence=?2 AND v.sequence=?3
               AND s.aggregate_type='invocation' AND s.aggregate_id=?4 AND s.event_type='InvocationStarted'
               AND v.causation_kind='event' AND v.aggregate_type='workflow_run' AND v.aggregate_id=?5
               AND v.project_id=?6 AND v.event_type='ContractEvaluated' AND v.actor_ref='system:harness'
               AND v.payload_state='full' AND v.schema_version=1",
            params![self.start.stream_id.to_string(), integer(self.start.sequence.as_u64())?,
                integer(self.verdict.sequence.as_u64())?, self.preparation.invocation_id.to_string(),task.run_id().to_string(),contract.project.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()?.ok_or_else(output_unavailable)?;
        let payload: Value = serde_json::from_str(&encoded)?;
        let (source_revision, _) = continuation::revisions(self.preparation.prepared_revision)?;
        if canonical_sha256(&payload)?.as_prefixed_str() != hash
            || payload.get("phase").and_then(Value::as_str) != Some("completion")
            || payload.get("run_id") != Some(&json!(task.run_id()))
            || payload.get("task_id") != Some(&json!(task.task_id()))
            || payload.get("invocation_id") != Some(&json!(self.preparation.invocation_id))
            || payload.get("attempt_id") != Some(&json!(self.preparation.attempt_id))
            || payload.get("definition_hash") != Some(&json!(task.definition_hash()))
            || payload.get("effective_bundle_hash") != Some(&json!(contract.plan_hash))
            || payload.get("workflow_version_id") != Some(&json!(task.workflow_version_id()))
            || payload.get("definition_node_id") != Some(&json!(contract.node_id))
            || payload.get("evaluated_subject_revision") != Some(&json!(source_revision))
            || payload
                .pointer("/contract_ref/registry_version_id")
                .and_then(Value::as_str)
                != Some(contract.pin.registry_version_id.as_str())
            || payload.pointer("/contract_ref/content_hash")
                != Some(&json!(contract.pin.content_hash))
            || payload.get("output_sha256") != Some(&json!(self.output))
        {
            return Err(output_unavailable());
        }
        let outcome = match (
            payload.get("verdict").and_then(Value::as_str),
            payload.get("completion_decision").and_then(Value::as_str),
        ) {
            (Some("pass"), Some("allowed")) => WorkflowOutputVerdict::Pass,
            (Some("fail"), Some("failed")) => WorkflowOutputVerdict::Fail,
            (Some("unknown"), Some("failed")) => WorkflowOutputVerdict::UnknownFailed,
            (Some("unknown"), Some("need_evidence")) => WorkflowOutputVerdict::UnknownBlocked,
            _ => return Err(output_unavailable()),
        };
        Ok(RecordedVerdict {
            outcome,
            run_revision: Revision::new(unsigned(run_revision)?),
        })
    }

    fn replay(
        &self,
        tx: &Transaction<'_>,
        task: &WorkerWorkflowTask,
        decision: Decision,
    ) -> Result<Option<EventCursor>, StoreError> {
        let prior: Option<(i64, String)> = tx.query_row(
            "SELECT r.sequence,json_extract(r.payload_json,'$.state') FROM events v
             JOIN events i ON i.causation_kind='event' AND i.causation_id=v.event_id
             JOIN events t ON t.causation_kind='event' AND t.causation_id=i.event_id
             JOIN events r ON r.causation_kind='event' AND r.causation_id=t.event_id
             WHERE v.stream_id=?1 AND v.sequence=?2 AND i.event_type='InvocationCompleted' AND i.aggregate_id=?3
               AND t.event_type IN ('TaskCompleted','TaskContractRejected') AND t.aggregate_id=?4
               AND r.event_type IN ('RunTerminated','RunBlocked') AND r.aggregate_id=?5 AND r.stream_id=v.stream_id",
            params![self.verdict.stream_id.to_string(),integer(self.verdict.sequence.as_u64())?,
                self.preparation.invocation_id.to_string(),task.task_id().to_string(),task.run_id().to_string()],
            |row| Ok((row.get(0)?,row.get(1)?)),
        ).optional()?;
        prior
            .map(|(sequence, state)| {
                if state != decision.run.to_string() {
                    return Err(output_unavailable());
                }
                Ok(EventCursor::new(
                    self.verdict.stream_id,
                    Sequence::new(unsigned(sequence)?),
                ))
            })
            .transpose()
    }

    fn commit(
        &self,
        tx: &Transaction<'_>,
        (config, daemon, now): (&StoreConfig, &DaemonStateRow, TimestampMs),
        task: &WorkerWorkflowTask,
        contract: &WorkerOutputContract,
        decision: Decision,
        expected_revision: Revision,
    ) -> Result<EventCursor, StoreError> {
        let prep = &self.preparation;
        let next = expected_revision.next();
        if integer(next.as_u64())? > MAX_WIRE_INTEGER {
            return Err(stale());
        }
        let ended = end_owned_invocation(tx, prep, now)?;
        let task_revision = task.advance_sequence_task(tx, StepState::Running, decision.step)?;
        let terminal = decision.run.is_terminal();
        let changed = tx.execute(
            "UPDATE workflow_runs SET state=?1,revision=?2,ended_at_ms=?3
             WHERE run_id=?4 AND state='running' AND revision=?5",
            params![
                decision.run.to_string(),
                integer(next.as_u64())?,
                terminal.then_some(now.as_i64()),
                task.run_id().to_string(),
                integer(expected_revision.as_u64())?,
            ],
        )?;
        if changed != 1 {
            return Err(stale());
        }
        tx.execute(
            "UPDATE workflow_timers SET state='cancelled',revision=revision+1 WHERE run_id=?1 AND state='armed'
             AND (step_id=?2 OR (?3 AND timer_kind='run_deadline' AND step_id IS NULL))",
            params![task.run_id().to_string(), task.step_id().to_string(), terminal],
        )?;
        tx_release_lease(tx, prep.admission.lease.lease_id)?;
        tx_release_capacity_reservation_verified(tx, now, prep.admission.reservation_id)?;

        let append = |aggregate, cause, kind, payload: Value| {
            append_causal_event(
                tx,
                config,
                (daemon, now),
                contract.project,
                aggregate,
                cause,
                (kind, &payload),
            )
        };
        let invocation_end = append(
            (
                AggregateKind::Invocation,
                prep.invocation_id.as_uuid(),
                ended,
            ),
            self.verdict,
            "InvocationCompleted",
            json!({
                "attempt_id": prep.attempt_id, "run_id": task.run_id(), "task_id": task.task_id(),
                "process_identity": self.identity, "process_exit_observed": true, "exit_code": self.exit_code,
                "output_sha256": self.output, "lease_id": prep.admission.lease.lease_id,
                "reservation_id": prep.admission.reservation_id, "fence": prep.admission.lease.fence,
                "start_sequence": self.start.sequence,
            }),
        )?;
        let task_event = if decision.step == StepState::Succeeded {
            "TaskCompleted"
        } else {
            "TaskContractRejected"
        };
        let task_end = append(
            (AggregateKind::Task, task.task_id().as_uuid(), task_revision),
            invocation_end,
            task_event,
            json!({
                "run_id": task.run_id(), "step_id": task.step_id(), "attempt_id": prep.attempt_id,
                "state": decision.step, "output_sha256": self.output, "contract_verdict_sequence": self.verdict.sequence,
            }),
        )?;
        let definition = task
            .native_sequence_definition()
            .ok_or_else(output_unavailable)?;
        append(
            (AggregateKind::WorkflowRun, task.run_id().as_uuid(), next),
            task_end,
            if terminal {
                "RunTerminated"
            } else {
                "RunBlocked"
            },
            json!({
                "run_id": task.run_id(), "workflow_version_id": task.workflow_version_id(),
                "definition_hash": task.definition_hash(), "effective_bundle_hash": contract.plan_hash,
                "definition_node_id": definition.pointer("/body/id"), "state": decision.run, "reason": decision.reason,
                "ended_at_ms": terminal.then_some(now), "output_sha256": self.output,
                "contract_verdict_sequence": self.verdict.sequence,
            }),
        )
    }
}

fn end_owned_invocation(
    tx: &Transaction<'_>,
    preparation: &WorkerLaunchPreparation,
    now: TimestampMs,
) -> Result<Revision, StoreError> {
    let (running, ended) = continuation::revisions(preparation.prepared_revision)?;
    let invocation_state =
        transition_invocation_state(InvocationState::Running, InvocationState::Completed)?;
    let attempt_state = transition_attempt(AttemptState::Running, AttemptState::Ended)?;
    let invocation = tx.execute(
        "UPDATE invocations SET state=?1,revision=?2,terminal_at_ms=?3,wait_reason=NULL
         WHERE invocation_id=?4 AND state='running' AND revision=?5",
        params![
            invocation_state.to_string(),
            ended,
            now.as_i64(),
            preparation.invocation_id.to_string(),
            running
        ],
    )?;
    let attempt = tx.execute(
        "UPDATE invocation_attempts SET state=?1,ended_at_ms=?2
         WHERE attempt_id=?3 AND invocation_id=?4 AND state='running'",
        params![
            attempt_state.to_string(),
            now.as_i64(),
            preparation.attempt_id.to_string(),
            preparation.invocation_id.to_string()
        ],
    )?;
    if invocation != 1 || attempt != 1 {
        return Err(stale());
    }
    Ok(Revision::new(unsigned(ended)?))
}

fn require_quiescent_sequence(
    tx: &Transaction<'_>,
    task: &WorkerWorkflowTask,
    prep: &WorkerLaunchPreparation,
    now: TimestampMs,
) -> Result<(), StoreError> {
    let clear: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM workflow_runs WHERE run_id=?1 AND state='running' AND step_activations_used=2)
            AND NOT EXISTS(SELECT 1 FROM tasks WHERE run_id=?1 AND task_id<>?2)
            AND NOT EXISTS(SELECT 1 FROM step_instances WHERE run_id=?1 AND step_id<>?3)
            AND NOT EXISTS(SELECT 1 FROM invocations WHERE (run_id=?1 AND invocation_id<>?4) OR parent_invocation_id=?4)
            AND NOT EXISTS(SELECT 1 FROM replay_workers WHERE run_id=?1)
            AND NOT EXISTS(SELECT 1 FROM actions WHERE run_id=?1 OR invocation_id=?4 OR step_id=?3)
            AND (SELECT COUNT(*) FROM workflow_timers WHERE run_id=?1)=2
            AND EXISTS(SELECT 1 FROM workflow_timers WHERE run_id=?1 AND timer_kind='run_deadline'
                AND step_id IS NULL AND state='armed' AND due_at_ms>?5)
            AND EXISTS(SELECT 1 FROM workflow_timers WHERE run_id=?1 AND timer_kind='step_timeout'
                AND step_id=?3 AND state='armed' AND due_at_ms>?5)",
        params![task.run_id().to_string(),task.task_id().to_string(),task.step_id().to_string(),
            prep.invocation_id.to_string(),now.as_i64()],
        |row| row.get(0),
    )?;
    if !clear {
        return Err(output_unavailable());
    }
    Ok(())
}
