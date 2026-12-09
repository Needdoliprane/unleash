// SPDX-License-Identifier: Apache-2.0
//! Observe exact task output from the current owned invocation attempt.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use unleash_domain::{
    AttemptId, DaemonMode, InvocationId, ProjectId, Revision, RunId, Sequence, Sha256Digest,
    TimestampMs,
};
use unleash_protocol::{EventCursor, MAX_FRAME_BYTES, canonical_sha256, parse_json_value_strict};

use crate::commands::{DaemonStateRow, read_daemon_state_conn, read_daemon_state_tx};
use crate::objects::{
    PrepareObjectRequest, PublishObjectReferenceRequest, has_owned_preparation_pin,
    read_prepared_evidence_bytes_bounded, read_verified_evidence_bytes_bounded,
    tx_publish_object_reference,
};
use crate::{
    StoreConfig, StoreError, UnleashStore, WorkflowValidationRegistryEntry,
    WorkflowValidationRegistryScope, WriteCriticality, workflow_run_plan::require_reference,
};

use super::super::{check_incarnation, integer, invalid, unsigned, validate_scope_and_subjects};
use super::continuation::{require_owned_attempt, revisions, stale, start_project};
use super::truth::{self, StagedTruthJudgment};
use super::workflow_task::{self, WorkerOutputContract, WorkflowTaskBinding};
use super::{WorkerLaunchPreparation, WorkerProcessObservation};

mod sequence;

pub(super) const ATTEMPT_OWNER: &str = "invocation_attempt";
pub(super) const OUTPUT_FIELD: &str = "output_candidate";

/// Result of the pinned completion rules, all using the same local output schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowOutputVerdict {
    /// The output satisfies its published schema.
    Pass,
    /// The output violates its published schema.
    Fail,
    /// The evaluator could not conclude and the published policy requires evidence.
    UnknownBlocked,
    /// The evaluator could not conclude and the published policy requires failure.
    UnknownFailed,
}

impl WorkflowOutputVerdict {
    const fn status(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::UnknownBlocked | Self::UnknownFailed => "unknown",
        }
    }

    const fn completion_decision(self) -> &'static str {
        match self {
            Self::Pass => "allowed",
            Self::Fail | Self::UnknownFailed => "failed",
            Self::UnknownBlocked => "need_evidence",
        }
    }
}

/// Qualified completion evaluation prepared by the daemon's local schema evaluator.
#[derive(Debug)]
pub struct WorkflowOutputContractVerdict {
    /// Outcome shared by the output-only rules and interpreted using their published policies.
    pub verdict: WorkflowOutputVerdict,
    /// Exact identifiers and canonical digests of the evaluated completion rules.
    pub rules: Vec<(String, Sha256Digest)>,
}

impl UnleashStore {
    /// Retient les octets JSON originaux reçus pour la tentative courante.
    ///
    /// Le curseur de démarrage et la réservation lient l'observation au worker
    /// détenu par le daemon. Cette collecte ne décide pas de la clôture et ne
    /// dispose d'aucune ressource d'exécution.
    ///
    /// # Errors
    /// Refuse un JSON invalide ou trop grand, une tentative qui a changé et
    /// une sortie concurrente différente. Une erreur préserve la référence publiée.
    pub fn record_invocation_output_candidate(
        &self,
        preparation: WorkerLaunchPreparation,
        start: EventCursor,
        identity: WorkerProcessObservation,
        output_json: &[u8],
    ) -> Result<Sha256Digest, StoreError> {
        let output_len = u64::try_from(output_json.len())
            .ok()
            .filter(|_| output_json.len() <= MAX_FRAME_BYTES)
            .ok_or_else(|| invalid("sortie de tentative trop grande"))?;
        let json = std::str::from_utf8(output_json)
            .map_err(|_| invalid("sortie de tentative JSON invalide"))?;
        parse_json_value_strict(json).map_err(|_| invalid("sortie de tentative JSON invalide"))?;

        let digest = Sha256Digest::from_bytes(output_json);
        let owner_id = preparation.attempt_id.to_string();
        let prepared = self.prepare_object(PrepareObjectRequest {
            object_hash: digest,
            byte_length: output_len,
            media_type: "application/json".to_owned(),
            owner_kind: ATTEMPT_OWNER.to_owned(),
            owner_id: owner_id.clone(),
        })?;
        let pin = prepared.pin_id.clone();
        let config = self.config().clone();
        let reference = PublishObjectReferenceRequest {
            pin_id: prepared.pin_id.clone(),
            object_hash: digest,
            object_generation: prepared.object_generation,
            owner_kind: ATTEMPT_OWNER.to_owned(),
            owner_id,
            source_field: OUTPUT_FIELD.to_owned(),
        };
        let written = if prepared.is_physical_writer {
            self.write_prepared_object_bytes(&prepared, output_json)
        } else {
            Ok(())
        };
        let verified = written.and_then(|()| {
            self.read_snapshot(|conn, _ctx| {
                let daemon = read_daemon_state_conn(conn)?;
                read_prepared_evidence_bytes_bounded(
                    conn,
                    &config,
                    &prepared,
                    &reference,
                    daemon.authority_generation,
                    MAX_FRAME_BYTES,
                )?;
                Ok(())
            })
        });
        let preparation = preparation.without_workflow_task();
        let result = verified.and_then(|()| {
            self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let daemon = read_daemon_state_tx(tx)?;
                let _ = require_current_start(tx, &daemon, &preparation, start, &identity)?;
                if let Some((prior, state)) = output_reference(tx, preparation.attempt_id)?
                    && (prior != digest || state != "live")
                {
                    return Err(StoreError::EvidenceUnavailable(
                        "sortie de tentative déjà attribuée ou purgée".to_owned(),
                    ));
                }
                if !has_owned_preparation_pin(tx, &reference, daemon.authority_generation)? {
                    return Err(StoreError::EvidenceUnavailable(
                        "pin de préparation de sortie indisponible".to_owned(),
                    ));
                }
                tx_publish_object_reference(tx, config.id_generator.as_ref(), now, &reference)?;
                Ok(digest)
            })
        });
        if result.is_err()
            && let Err(error) = self.release_pin(&pin)
        {
            tracing::warn!(code = %error.error_code(), "Pin de sortie à réconcilier");
        }
        result
    }

    /// Relit la sortie candidate de cette tentative dans la lignée courante.
    /// La relecture après réouverture conserve l'identité de la tentative.
    ///
    /// # Errors
    /// Retourne une erreur si les octets ou la référence ne sont plus vérifiables.
    pub fn read_invocation_output_candidate(
        &self,
        attempt: AttemptId,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        self.read_snapshot(|conn, _ctx| {
            retained_output_digest(conn, attempt, None)?
                .map(|digest| {
                    read_verified_evidence_bytes_bounded(
                        conn,
                        self.config(),
                        digest,
                        MAX_FRAME_BYTES,
                    )
                })
                .transpose()
        })
    }

    /// Lit dans un même snapshot le candidat exact, le pin du contrat et son profil.
    /// Le skill déjà remis au worker est revérifié dans le plan engagé.
    ///
    /// # Errors
    /// Refuse une observation différente ou toute référence du plan devenue indisponible.
    pub fn read_invocation_output_contract_evidence(
        &self,
        preparation: &WorkerLaunchPreparation,
        digest: Sha256Digest,
    ) -> Result<(Vec<u8>, WorkflowValidationRegistryEntry, Value), StoreError> {
        self.read_snapshot(|conn, _ctx| {
            let (bytes, _, contract) =
                read_output_contract(conn, self.config(), preparation, digest)?;
            Ok((bytes, contract.pin, contract.profile))
        })
    }

    /// Evaluate the exact retained candidate using the daemon's trusted local evaluator.
    /// A completion verdict is committed for the running attempt and its pinned run.
    /// The recorded decision describes the contract result and leaves transitions to the harness.
    /// The evaluator receives the candidate bytes, decoded skill, contract pin and decoded profile.
    /// Returns no event when the pinned skill contains no applicable completion rules.
    /// # Errors
    /// Refuses unavailable or stale evidence, diverging replay, or an incomplete evaluation.
    pub fn record_invocation_output_contract_verdict(
        &self,
        preparation: &WorkerLaunchPreparation,
        (start, identity): (EventCursor, WorkerProcessObservation),
        digest: Sha256Digest,
        evaluate: impl FnOnce(
            &[u8],
            &Value,
            &WorkflowValidationRegistryEntry,
            &Value,
        ) -> Result<Option<WorkflowOutputContractVerdict>, StoreError>,
    ) -> Result<Option<EventCursor>, StoreError> {
        let task = preparation.workflow_task().ok_or_else(output_unavailable)?;
        let (bytes, binding, contract) = self.read_snapshot(|conn, _ctx| {
            read_output_contract(conn, self.config(), preparation, digest)
        })?;
        let skill = task.entry_skill().ok_or_else(output_unavailable)?;
        let skill = std::str::from_utf8(skill.bytes()).map_err(|_| output_unavailable())?;
        let skill = parse_json_value_strict(skill).map_err(|_| output_unavailable())?;
        let evaluated = evaluate(&bytes, &skill, &contract.pin, &contract.profile)?;
        let expected = pinned_completion_rules(&skill)?;
        let evaluation = match evaluated {
            None if expected.is_empty() => return Ok(None),
            Some(evaluation) if !expected.is_empty() && evaluation.rules == expected => evaluation,
            _ => {
                return Err(StoreError::EvidenceUnavailable(
                    "incomplete evaluation of pinned completion rules".into(),
                ));
            }
        };
        let rules: Vec<_> = evaluation
            .rules
            .iter()
            .map(|(id, hash)| {
                json!({
                    "rule_id": id, "rule_sha256": hash, "validator": "json_schema",
                    "status": evaluation.verdict.status(),
                })
            })
            .collect();
        self.commit_completion_evaluation_tx(
            preparation,
            (start, identity),
            digest,
            binding,
            contract,
            evaluation.verdict,
            rules,
            None,
        )
        .map(|res| res.map(|(verdict_cursor, _)| verdict_cursor))
    }

    /// Evaluates ALL pinned completion rules (including `json_schema`, `test_execution_matches`,
    /// `claim_predicate_matches`, and legacy truth validators) and persists `ContractEvaluated`
    /// along with an optional `ContractualJudgmentRecorded` in one atomic writer transaction.
    ///
    /// Returns `None` when the pinned skill contains no completion rules; otherwise returns
    /// `(verdict_cursor, judgment_cursor_opt)`.
    ///
    /// # Errors
    /// Refuses incomplete evaluation, unavailable/stale evidence, diverging replay, or storage errors.
    pub fn record_invocation_completion_evaluation(
        &self,
        preparation: &WorkerLaunchPreparation,
        (start, identity): (EventCursor, WorkerProcessObservation),
        digest: Sha256Digest,
        evaluate: impl FnOnce(
            &[u8],
            &Value,
            &WorkflowValidationRegistryEntry,
            &Value,
        ) -> Result<
            Option<(WorkflowOutputVerdict, Vec<Value>, Option<Value>)>,
            StoreError,
        >,
    ) -> Result<Option<(EventCursor, Option<EventCursor>)>, StoreError> {
        let task = preparation.workflow_task().ok_or_else(output_unavailable)?;
        let run = task.run_id();
        let (bytes, binding, contract) = self.read_snapshot(|conn, _ctx| {
            read_output_contract(conn, self.config(), preparation, digest)
        })?;
        let skill = task.entry_skill().ok_or_else(output_unavailable)?;
        let skill = std::str::from_utf8(skill.bytes()).map_err(|_| output_unavailable())?;
        let skill = parse_json_value_strict(skill).map_err(|_| output_unavailable())?;
        let expected = pinned_all_completion_rules(&skill)?;
        let evaluated = evaluate(&bytes, &skill, &contract.pin, &contract.profile)?;
        let (verdict, rule_results, judgment_spec) = match evaluated {
            None if expected.is_empty() => return Ok(None),
            Some((verdict, rule_results, judgment_spec))
                if !expected.is_empty()
                    && completion_rule_results_match(&expected, &rule_results) =>
            {
                (verdict, rule_results, judgment_spec)
            }
            _ => {
                return Err(StoreError::EvidenceUnavailable(
                    "incomplete evaluation of pinned completion rules".into(),
                ));
            }
        };
        let staged_judgment = match judgment_spec {
            Some(ref spec) => Some(truth::stage_truth_judgment_cas(
                self,
                self.config(),
                run,
                preparation,
                spec,
            )?),
            None => None,
        };
        self.commit_completion_evaluation_tx(
            preparation,
            (start, identity),
            digest,
            binding,
            contract,
            verdict,
            rule_results,
            staged_judgment,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Commit transactionnel atomique de ContractEvaluated + jugement optionnel sur pins vérifiés"
    )]
    fn commit_completion_evaluation_tx(
        &self,
        preparation: &WorkerLaunchPreparation,
        (start, identity): (EventCursor, WorkerProcessObservation),
        digest: Sha256Digest,
        binding: WorkflowTaskBinding,
        contract: WorkerOutputContract,
        verdict: WorkflowOutputVerdict,
        rule_results: Vec<Value>,
        staged_judgment: Option<StagedTruthJudgment>,
    ) -> Result<Option<(EventCursor, Option<EventCursor>)>, StoreError> {
        let task = preparation.workflow_task().ok_or_else(output_unavailable)?;
        let run = task.run_id();
        let versions = contract
            .profile
            .get("execution_versions")
            .ok_or_else(output_unavailable)?
            .clone();
        let scope = match contract.pin.scope {
            WorkflowValidationRegistryScope::Global => json!({"kind": "global"}),
            WorkflowValidationRegistryScope::Project(project) => {
                json!({"kind": "project", "owner_id": project})
            }
        };
        let config = self.config().clone();
        let preparation = preparation.clone();
        let pin_to_cleanup = staged_judgment.as_ref().map(|s| s.handle.pin_id.clone());
        let tx_res = self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = read_daemon_state_tx(tx)?;
            let (subject_revision, project) =
                require_current_start(tx, &daemon, &preparation, start, &identity)?;
            if project != Some(contract.project)
                || workflow_task::read_binding(tx, preparation.invocation_id)?.as_ref()
                    != Some(&binding)
            {
                return Err(stale());
            }
            let run_revision = running_run_revision(tx, run)?.ok_or_else(stale)?;
            let task = preparation.workflow_task().ok_or_else(output_unavailable)?;
            binding.require_output_contract_pins(tx, task, &contract)?;
            require_reference(
                tx,
                ATTEMPT_OWNER,
                &preparation.attempt_id.to_string(),
                OUTPUT_FIELD,
                digest,
            )?;
            let payload = json!({
                "run_id": run, "workflow_version_id": task.workflow_version_id(),
                "definition_hash": task.definition_hash(), "effective_bundle_hash": contract.plan_hash,
                "definition_node_id": contract.node_id, "task_id": task.task_id(),
                "invocation_id": preparation.invocation_id, "attempt_id": preparation.attempt_id,
                "evaluated_subject_revision": subject_revision, "phase": "completion",
                "contract_ref": {
                    "registry_version_id": contract.pin.registry_version_id.as_str(),
                    "content_hash": contract.pin.content_hash, "scope": scope,
                },
                "output_sha256": digest, "execution_versions": versions, "rule_results": rule_results,
                "verdict": verdict.status(),
                "completion_decision": verdict.completion_decision(),
            });
            let verdict_cursor = append_output_verdict(
                tx,
                &config,
                (&daemon, now),
                (run, run_revision, contract.project),
                start,
                &payload,
            )?;
            let judgment_outcome = match staged_judgment {
                Some(ref staged) => Some(truth::persist_truth_judgment_in_tx(
                    tx,
                    &config,
                    (&daemon, now),
                    (run, contract.project),
                    verdict_cursor,
                    staged,
                )?),
                None => None,
            };
            Ok((verdict_cursor, judgment_outcome))
        });
        match tx_res {
            Ok((verdict_cursor, judgment_outcome)) => {
                let (judgment_cursor, newly_published) = match judgment_outcome {
                    Some((cursor, created)) => (Some(cursor), created),
                    None => (None, true),
                };
                if !newly_published && let Some(pin) = pin_to_cleanup.as_deref() {
                    let _ = self.release_pin(pin);
                }
                Ok(Some((verdict_cursor, judgment_cursor)))
            }
            Err(err) => {
                if let Some(pin) = pin_to_cleanup.as_deref() {
                    let _ = self.release_pin(pin);
                }
                Err(err)
            }
        }
    }
}

pub(super) fn output_unavailable() -> StoreError {
    StoreError::EvidenceUnavailable("pinned worker output evidence unavailable".into())
}

fn pinned_all_completion_rules(skill: &Value) -> Result<Vec<(String, Sha256Digest)>, StoreError> {
    let rules = skill
        .pointer("/contract/rules")
        .and_then(Value::as_array)
        .ok_or_else(output_unavailable)?;
    rules
        .iter()
        .filter(|rule| rule.get("phase").and_then(Value::as_str) == Some("completion"))
        .map(|rule| {
            let id = rule
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(output_unavailable)?;
            Ok((id.to_owned(), canonical_sha256(rule)?))
        })
        .collect()
}

fn completion_rule_results_match(expected: &[(String, Sha256Digest)], actual: &[Value]) -> bool {
    if expected.len() != actual.len() {
        return false;
    }
    expected
        .iter()
        .zip(actual.iter())
        .all(|((exp_id, exp_hash), val)| {
            let id_ok = val.get("rule_id").and_then(Value::as_str) == Some(exp_id.as_str());
            let hash_ok = val
                .get("rule_sha256")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<Sha256Digest>().ok())
                .is_some_and(|h| h == *exp_hash);
            id_ok && hash_ok
        })
}

fn pinned_completion_rules(skill: &Value) -> Result<Vec<(String, Sha256Digest)>, StoreError> {
    let rules = skill
        .pointer("/contract/rules")
        .and_then(Value::as_array)
        .ok_or_else(output_unavailable)?;
    rules
        .iter()
        .filter(|rule| {
            rule.get("phase").and_then(Value::as_str) == Some("completion")
                && rule.pointer("/parameters/target").and_then(Value::as_str) == Some("output")
        })
        .map(|rule| {
            let id = rule
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(output_unavailable)?;
            Ok((id.to_owned(), canonical_sha256(rule)?))
        })
        .collect()
}

pub(super) fn read_output_contract(
    conn: &Connection,
    config: &StoreConfig,
    preparation: &WorkerLaunchPreparation,
    digest: Sha256Digest,
) -> Result<(Vec<u8>, WorkflowTaskBinding, WorkerOutputContract), StoreError> {
    let task = preparation.workflow_task().ok_or_else(output_unavailable)?;
    let retained = retained_output_digest(
        conn,
        preparation.attempt_id,
        Some(preparation.invocation_id),
    )?;
    if retained != Some(digest) {
        return Err(output_unavailable());
    }
    let bytes = read_verified_evidence_bytes_bounded(conn, config, digest, MAX_FRAME_BYTES)?;
    let binding = workflow_task::read_binding(conn, preparation.invocation_id)?
        .ok_or_else(output_unavailable)?;
    let contract = binding.read_output_contract(conn, config, task)?;
    Ok((bytes, binding, contract))
}

pub(super) fn running_run_revision(
    conn: &Connection,
    run: RunId,
) -> Result<Option<Revision>, StoreError> {
    conn.query_row(
        "SELECT revision FROM workflow_runs WHERE run_id=?1 AND state='running'",
        [run.to_string()],
        |row| row.get(0),
    )
    .optional()?
    .map(|value| unsigned(value).map(Revision::new))
    .transpose()
}

fn append_output_verdict(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    (daemon, now): (&DaemonStateRow, TimestampMs),
    (run, revision, project): (RunId, Revision, ProjectId),
    start: EventCursor,
    payload: &Value,
) -> Result<EventCursor, StoreError> {
    let stream = daemon.stream_id.to_string();
    let run_key = run.to_string();
    let start_id: String = tx.query_row(
        "SELECT event_id FROM events WHERE stream_id=?1 AND sequence=?2",
        params![stream, integer(start.sequence.as_u64())?],
        |row| row.get(0),
    )?;
    let payload_hash = canonical_sha256(payload)?.to_string();
    // The causal start ID survives evidence retention and identifies the one permitted verdict.
    let prior: Option<(i64, String)> = tx
        .query_row(
            "SELECT sequence,payload_hash FROM events WHERE stream_id=?1 AND aggregate_type='workflow_run'
             AND aggregate_id=?2 AND event_type='ContractEvaluated' AND causation_kind='event'
             AND causation_id=?3",
            params![stream, run_key, start_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((sequence, prior_hash)) = prior {
        if prior_hash != payload_hash {
            return Err(output_unavailable());
        }
        return Ok(EventCursor::new(
            daemon.stream_id,
            Sequence::new(unsigned(sequence)?),
        ));
    }
    append_causal_event(
        tx,
        config,
        (daemon, now),
        project,
        (crate::AggregateKind::WorkflowRun, run.as_uuid(), revision),
        start,
        ("ContractEvaluated", payload),
    )
}

pub(super) fn append_causal_event(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    (daemon, now): (&DaemonStateRow, TimestampMs),
    project: ProjectId,
    (aggregate, id, revision): (crate::AggregateKind, uuid::Uuid, Revision),
    cause: EventCursor,
    (kind, payload): (&str, &Value),
) -> Result<EventCursor, StoreError> {
    let stream = daemon.stream_id.to_string();
    if cause.stream_id != daemon.stream_id {
        return Err(stale());
    }
    let (parent, correlation): (String, String) = tx.query_row(
        "SELECT event_id,correlation_id FROM events WHERE stream_id=?1 AND sequence=?2",
        params![stream, integer(cause.sequence.as_u64())?],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let event = config.id_generator.new_uuid();
    let (actor, sensitivity) = if matches!(aggregate, crate::AggregateKind::Invocation) {
        ("system:scheduler", "restricted")
    } else {
        ("system:harness", "project")
    };
    tx.execute(
        "INSERT INTO events(event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,
            event_ordinal,event_type,schema_version,project_id,actor_ref,actor_id,occurred_at_ms,
            recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,causation_kind,
            causation_id,correlation_id)
         VALUES(?1,?2,?3,?4,?5,(SELECT COALESCE(MAX(event_ordinal)+1,0) FROM events
            WHERE aggregate_type=?3 AND aggregate_id=?4 AND aggregate_revision=?5),
            ?6,1,?7,?8,?8,?9,?9,?10,'full',?11,?12,'event',?13,?14)",
        params![
            event.to_string(),
            stream,
            aggregate.as_str(),
            id.to_string(),
            integer(revision.as_u64())?,
            kind,
            project.to_string(),
            actor,
            now.as_i64(),
            serde_json::to_string(payload)?,
            canonical_sha256(payload)?.to_string(),
            sensitivity,
            parent,
            correlation,
        ],
    )?;
    let sequence = Sequence::new(unsigned(tx.last_insert_rowid())?);
    for destination in ["clients", "harness"] {
        tx.execute(
            "INSERT INTO outbox(event_id,destination,state,next_attempt_at_ms,authority_generation,
                consumer_version,delivery_key) VALUES(?1,?2,'pending',?3,?4,?5,?6)",
            params![
                event.to_string(),
                destination,
                now.as_i64(),
                daemon.authority_generation.to_string(),
                config.consumer_version,
                format!("{event}:{destination}")
            ],
        )?;
    }
    Ok(EventCursor::new(daemon.stream_id, sequence))
}

fn retained_output_digest(
    conn: &Connection,
    attempt: AttemptId,
    invocation: Option<InvocationId>,
) -> Result<Option<Sha256Digest>, StoreError> {
    let in_lineage: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM invocation_attempts a
         JOIN daemon_state d ON d.singleton=1 AND d.authority_generation=a.authority_generation
         WHERE a.attempt_id=?1 AND (?2 IS NULL OR a.invocation_id=?2))",
        params![attempt.to_string(), invocation.map(|id| id.to_string())],
        |row| row.get(0),
    )?;
    if !in_lineage {
        return Ok(None);
    }
    let Some((digest, state)) = output_reference(conn, attempt)? else {
        return Ok(None);
    };
    if state != "live" {
        return Err(StoreError::EvidenceUnavailable(
            "sortie de tentative purgée".to_owned(),
        ));
    }
    Ok(Some(digest))
}

pub(super) fn require_current_start(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    preparation: &WorkerLaunchPreparation,
    start: EventCursor,
    identity: &WorkerProcessObservation,
) -> Result<(Revision, Option<ProjectId>), StoreError> {
    let lease = &preparation.admission.lease;
    check_incarnation(daemon, lease.authority_generation, lease.daemon_epoch)?;
    if !matches!(
        daemon.mode,
        DaemonMode::Ready | DaemonMode::Draining | DaemonMode::Degraded
    ) || start.stream_id != daemon.stream_id
        || start.sequence <= preparation.event_cursor.sequence
        || identity.boot_identity != daemon.boot_identity
        || identity.owner_uid != daemon.owner_uid
    {
        return Err(stale());
    }
    let (running_revision, _) = revisions(preparation.prepared_revision)?;
    let project = start_project(tx, preparation, start, identity, running_revision)?;
    validate_scope_and_subjects(tx, preparation.admission.unit, project)?;
    require_owned_attempt(tx, daemon, preparation)?;
    let running: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM invocations
         WHERE invocation_id=?1 AND state='running' AND revision=?2)",
        params![preparation.invocation_id.to_string(), running_revision],
        |row| row.get(0),
    )?;
    if !running {
        return Err(stale());
    }
    Ok((Revision::new(unsigned(running_revision)?), project))
}

fn output_reference(
    conn: &Connection,
    attempt: AttemptId,
) -> Result<Option<(Sha256Digest, String)>, StoreError> {
    let mut statement = conn.prepare(
        "SELECT object_hash,state FROM object_references
         WHERE owner_kind=?1 AND owner_id=?2 AND source_field=?3 LIMIT 2",
    )?;
    let mut rows = statement.query(params![ATTEMPT_OWNER, attempt.to_string(), OUTPUT_FIELD])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let digest: String = row.get(0)?;
    let state = row.get(1)?;
    if rows.next()?.is_some() {
        return Err(StoreError::EvidenceUnavailable(
            "plusieurs sorties pour la même tentative".to_owned(),
        ));
    }
    Ok(Some((digest.parse()?, state)))
}
