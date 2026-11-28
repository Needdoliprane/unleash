//! Attaches ordinary model authorization to an existing, running worker attempt.

use rusqlite::{OptionalExtension, Transaction, named_params};
use serde_json::{Map, Value, json};
use unleash_domain::{
    AgentId, AttemptId, Fence, InvocationId, LeaseId, MissionId, Revision, RunId, StepId, TimestampMs,
};
use unleash_protocol::{MAX_FRAME_BYTES, canonical_sha256};

use super::{BrokerCause, BrokerIntent, DaemonStateRow, integer, invalid};
use crate::commands::ensure_scope_not_frozen_tx;
use crate::leases::{FenceAssertion, tx_validate_lease_fence};
use crate::policies_secrets::{SubjectKind, ensure_subject_not_blocked_tx};
use crate::StoreError;

pub(super) fn expected_subject(
    intent: &BrokerIntent,
    invocation_id: InvocationId,
    attempt_id: AttemptId,
) -> Result<Value, StoreError> {
    let BrokerCause::Event { event_id } = intent.cause else {
        return Err(invalid("une autorisation modèle exige un événement de démarrage"));
    };
    let verb = intent.manifest.get("verb").and_then(Value::as_str);
    if !matches!(
        verb,
        Some("model.responses.stream" | "model.messages.stream" | "model.ollama.chat")
    ) || intent.project_id.is_none()
        || intent.lineage_fence.fence == Fence::new(0)
        || intent.manifest.get("effects_class") != Some(&json!("model_dispatch"))
        || intent.manifest.get("provenance") != Some(&json!({"origin": "engine_internal"}))
        || intent.manifest.get("secret_refs") != Some(&json!([]))
    {
        return Err(invalid("intention modèle d'invocation non qualifiée"));
    }
    let subject = subject(intent)?;
    let agent: AgentId = serde_json::from_value(required_field(subject, "agent_id")?.clone())?;
    let mission: Option<MissionId> =
        serde_json::from_value(required_field(subject, "mission_id")?.clone())?;
    // The exact role pin is retained in the effective bundle. This path has no
    // separate producer for a structured role version in a model action subject.
    Ok(json!({
        "kind": "invocation",
        "principal_id": intent.principal_id,
        "cause_ref": format!("event:{event_id}"),
        "invocation_id": invocation_id,
        "attempt_id": attempt_id,
        "replay_worker_id": null,
        "agent_id": agent,
        "mission_id": mission,
        "role_version": null
    }))
}

fn subject(intent: &BrokerIntent) -> Result<&Map<String, Value>, StoreError> {
    intent
        .manifest
        .get("subject")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("sujet d'invocation absent"))
}

fn required_field<'a>(subject: &'a Map<String, Value>, key: &str) -> Result<&'a Value, StoreError> {
    subject
        .get(key)
        .ok_or_else(|| invalid("identité d'invocation absente du manifeste"))
}

const RUNNING_START: &str = "
    SELECT l.lease_id, i.run_id, i.step_id, b.scope_id, e.payload_json, e.payload_hash
    FROM events e
    JOIN invocations i ON i.invocation_id=e.aggregate_id
    JOIN invocation_attempts t ON t.invocation_id=i.invocation_id AND t.attempt_id=:attempt
    JOIN agents a ON a.agent_id=i.agent_id
    JOIN projects pr ON pr.project_id=a.project_id AND pr.state='active'
    JOIN sessions s ON s.session_id=i.session_id AND s.agent_id=a.agent_id
    JOIN effective_bundles b ON b.bundle_hash=i.effective_bundle_hash
    JOIN object_records bundle ON bundle.object_hash=b.content_object_hash AND bundle.state='live'
    JOIN context_manifests m ON m.manifest_id=i.context_manifest_id AND m.session_id=s.session_id
    JOIN context_manifests initial ON initial.manifest_id=b.initial_context_manifest_id
                                AND initial.session_id=s.session_id
    JOIN object_records context ON context.object_hash=m.content_hash AND context.state='live'
    JOIN resource_leases l ON l.lease_id=json_extract(e.payload_json, '$.lease_id')
    JOIN capacity_reservations c ON c.reservation_id=json_extract(e.payload_json, '$.reservation_id')
    JOIN execution_reservation_owners o ON o.reservation_id=c.reservation_id
                                       AND o.invocation_id=i.invocation_id AND o.attempt_id=t.attempt_id
    JOIN capacity_pools p ON p.pool_id=c.pool_id
    LEFT JOIN workflow_runs w ON w.run_id=i.run_id
    LEFT JOIN missions wm ON wm.mission_id=w.mission_id
    WHERE e.event_id=:event AND e.stream_id=:stream
      AND e.event_type='InvocationStarted' AND e.schema_version=1 AND e.payload_state='full'
      AND length(e.payload_json)<=:max_payload
      AND e.aggregate_type='invocation' AND i.invocation_id=:invocation
      AND e.aggregate_revision=i.revision AND e.project_id=:project
      AND e.actor_id=:actor AND e.actor_ref=:actor
      AND json_extract(e.payload_json, '$.attempt_id')=t.attempt_id
      AND json_extract(e.payload_json, '$.authority_generation')=:authority
      AND json_extract(e.payload_json, '$.daemon_epoch')=:epoch
      AND json_extract(e.payload_json, '$.fence')=:fence
      AND json_extract(e.payload_json, '$.process_identity.owner_uid')=:uid
      AND json_extract(e.payload_json, '$.process_identity.boot_identity')=:boot
      AND json_extract(e.payload_json, '$.context_manifest_id')=m.manifest_id
      AND json_extract(e.payload_json, '$.context_manifest_digest')=m.content_hash
      AND json_extract(e.payload_json, '$.scope_id')=b.scope_id
      AND json_extract(e.payload_json, '$.scope_revision')=b.scope_revision
      AND b.schema_version=1 AND b.scope_revision=:scope_revision
      AND b.bundle_hash=b.content_object_hash
      AND a.agent_id=:agent AND a.project_id=:project AND a.state IN ('eligible', 'active')
      AND s.state='open' AND wm.mission_id IS :mission
      AND (i.run_id IS NULL OR (wm.project_id=:project AND w.state='running'
                             AND w.workflow_version_id=b.workflow_version_id))
      AND (i.step_id IS NULL OR EXISTS (
             SELECT 1 FROM step_instances si WHERE si.step_id=i.step_id AND si.run_id=i.run_id))
      AND i.state='running' AND t.state='running'
      AND t.authority_generation=:authority AND t.daemon_epoch=:epoch AND t.fence=:fence
      AND l.owner_id=i.invocation_id AND l.owner_type='agent_invocation'
      AND l.resource_kind='execution' AND l.resource_key=:resource
      AND l.state='held' AND l.authority_generation=:authority AND l.daemon_epoch=:epoch
      AND l.fence=:fence AND l.boot_identity=:boot
      AND l.expires_at_ms>:now AND l.expires_at_ms>=:deadline
      AND c.owner_id=i.invocation_id AND c.owner_type='agent_invocation'
      AND c.state='held' AND c.amount=1 AND c.admission_class=i.admission_class
      AND c.authority_generation=:authority AND c.daemon_epoch=:epoch
      AND p.pool_kind='execution' AND p.scope_key='global' AND p.unit='slot'";

struct StartRow {
    lease_id: String,
    run_id: Option<String>,
    step_id: Option<String>,
    scope_id: String,
    payload: String,
    payload_hash: String,
}

pub(super) struct RunningInvocation {
    invocation_id: InvocationId,
    attempt_id: AttemptId,
    lease_id: LeaseId,
    run_id: Option<RunId>,
    step_id: Option<StepId>,
    scope_id: String,
}

pub(super) fn validate_running(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    intent: &BrokerIntent,
    actor: &str,
    invocation_id: InvocationId,
    attempt_id: AttemptId,
) -> Result<RunningInvocation, StoreError> {
    let (Some(project), BrokerCause::Event { event_id }) = (intent.project_id, &intent.cause) else {
        return Err(invalid("cause ou projet d'invocation absent"));
    };
    let subject = subject(intent)?;
    let agent = subject.get("agent_id").and_then(Value::as_str);
    let mission = subject.get("mission_id").and_then(Value::as_str);
    let fence = intent.lineage_fence.fence;
    let max_payload = i64::try_from(MAX_FRAME_BYTES)
        .map_err(|_| invalid("limite du payload de démarrage hors plage"))?;
    let start = tx
        .query_row(
            RUNNING_START,
            named_params! {
                ":event": event_id.to_string(),
                ":stream": daemon.stream_id.to_string(),
                ":project": project.to_string(),
                ":actor": actor,
                ":invocation": invocation_id.to_string(),
                ":attempt": attempt_id.to_string(),
                ":authority": daemon.authority_generation.to_string(),
                ":epoch": integer(daemon.daemon_epoch.as_u64())?,
                ":fence": integer(fence.as_u64())?,
                ":uid": i64::from(daemon.owner_uid),
                ":boot": daemon.boot_identity,
                ":scope_revision": integer(intent.scope_revision.as_u64())?,
                ":agent": agent,
                ":mission": mission,
                ":resource": format!("agent_invocation:{invocation_id}"),
                ":now": now.as_i64(),
                ":deadline": intent.action_deadline.as_i64(),
                ":max_payload": max_payload,
            },
            |row| {
                Ok(StartRow {
                    lease_id: row.get(0)?,
                    run_id: row.get(1)?,
                    step_id: row.get(2)?,
                    scope_id: row.get(3)?,
                    payload: row.get(4)?,
                    payload_hash: row.get(5)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::EvidenceUnavailable(
                "démarrage de tentative modèle non attribuable".to_owned(),
            )
        })?;
    let payload: Value = serde_json::from_str(&start.payload)?;
    if canonical_sha256(&payload)?.as_prefixed_str() != start.payload_hash {
        return Err(invalid("empreinte du démarrage de tentative divergente"));
    }
    let lease_id = start.lease_id.parse()?;
    tx_validate_lease_fence(
        tx,
        daemon.authority_generation,
        daemon.daemon_epoch,
        &FenceAssertion {
            lease_id,
            authority_generation: daemon.authority_generation,
            daemon_epoch: daemon.daemon_epoch,
            fence,
            owner_id: invocation_id.to_string(),
        },
    )?;
    let agent = agent.ok_or_else(|| invalid("agent du sujet modèle absent"))?;
    ensure_subject_not_blocked_tx(tx, SubjectKind::Agent, agent, Some(project))?;
    if let Some(run) = &start.run_id {
        ensure_subject_not_blocked_tx(tx, SubjectKind::Workflow, run, Some(project))?;
    }
    let run_id = start.run_id.map(|id| id.parse()).transpose()?;
    ensure_scope_not_frozen_tx(tx, Some(project), Some(&start.scope_id), run_id)?;
    Ok(RunningInvocation {
        invocation_id,
        attempt_id,
        lease_id,
        run_id,
        step_id: start.step_id.map(|id| id.parse()).transpose()?,
        scope_id: start.scope_id,
    })
}

impl RunningInvocation {
    pub(super) fn insert_action(
        &self,
        tx: &Transaction<'_>,
        intent: &BrokerIntent,
        revision: Revision,
        now: TimestampMs,
    ) -> Result<(), StoreError> {
        tx.execute(
            "INSERT INTO actions
                (action_id,origin_kind,run_id,step_id,invocation_id,attempt_id,action_type,
                 payload_hash,policy_revision,resource_lease_id,authority_generation,daemon_epoch,
                 fence,state,reconcile_strategy,revision,created_at_ms,project_id,scope_key)
             VALUES (:action,'invocation',:run,:step,:invocation,:attempt,:verb,
                 :payload,:policy,:lease,:authority,:epoch,:fence,'authorizing',
                 :reconciliation,:revision,:now,:project,:scope)",
            named_params! {
                ":action": intent.action_id.to_string(),
                ":run": self.run_id.map(|id| id.to_string()),
                ":step": self.step_id.map(|id| id.to_string()),
                ":invocation": self.invocation_id.to_string(),
                ":attempt": self.attempt_id.to_string(),
                ":verb": intent.manifest.get("verb").and_then(Value::as_str),
                ":payload": intent.payload_digest.as_prefixed_str(),
                ":policy": integer(intent.policy_revision.as_u64())?,
                ":lease": self.lease_id.to_string(),
                ":authority": intent.lineage_fence.authority_generation.to_string(),
                ":epoch": integer(intent.lineage_fence.epoch.as_u64())?,
                ":fence": integer(intent.lineage_fence.fence.as_u64())?,
                ":reconciliation": intent.reconcile_strategy.to_string(),
                ":revision": integer(revision.as_u64())?,
                ":now": now.as_i64(),
                ":project": intent.project_id.map(|id| id.to_string()),
                ":scope": self.scope_id,
            },
        )?;
        Ok(())
    }
}
