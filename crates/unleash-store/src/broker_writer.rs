// SPDX-License-Identifier: Apache-2.0
//! Writer du journal broker. Aucun appel Guard, exécuteur ou I/O externe dans ces transactions.
use crate::broker_phases::{
    BROKER_PHASE_SCHEMA_VERSION, BrokerActionSnapshot, BrokerAuthorizationCause,
    BrokerAuthorizationDecision, BrokerAuthorizationOutcome, BrokerCause, BrokerEvaluation,
    BrokerExecutor, BrokerIntent, BrokerObservationCause, BrokerPhase, BrokerPhaseCommit,
    BrokerPhaseRequest, BrokerPhaseStore,
};
use crate::commands::{
    DaemonStateRow, ensure_scope_not_frozen_tx, read_daemon_state_conn, read_daemon_state_tx,
};
use crate::policies_secrets::{
    GuardPolicyMode, GuardTransport, PolicyIsolationMode, SubjectKind,
    ensure_subject_not_blocked_tx, read_policy_summary_conn,
};
use crate::{StoreConfig, StoreCutpoint, StoreError};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use unleash_domain::{
    ActionId, ActionOrigin, ActionState, DaemonMode, DispatchId, Fence, LineageFence, Revision,
    Sequence, Sha256Digest, TimestampMs,
};
use unleash_protocol::{
    EventCursor, RetryClass, canonical_sha256, worktrees::is_worktree_branch_ref,
};

struct ApprovedPhase2Row {
    resolution_id: String,
    stored_scope: String,
    stored_payload_digest: String,
    stored_actor: String,
    action_scope: Option<String>,
    action_auth_ref: Option<String>,
    cmd_type: String,
    cmd_state: String,
    cmd_digest: String,
}

fn invalid(message: &'static str) -> StoreError {
    StoreError::InvalidArgument {
        reason: None,
        message: message.to_owned(),
    }
}
fn integer(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| invalid("entier broker hors plage SQLite"))
}
fn phase_key(phase: &BrokerPhase) -> String {
    match phase {
        BrokerPhase::Observation {
            observation_revision,
            ..
        } => format!("observation:{}", observation_revision.as_u64()),
        _ => phase.kind().to_owned(),
    }
}
fn intent_digest(phase: &BrokerPhase) -> Sha256Digest {
    match phase {
        BrokerPhase::Authorizing { intent } => intent.intent_digest,
        BrokerPhase::Authorization { intent_digest, .. }
        | BrokerPhase::Dispatch { intent_digest, .. }
        | BrokerPhase::Observation { intent_digest, .. } => *intent_digest,
    }
}

fn phase_document(evaluation: BrokerEvaluation, phase: &BrokerPhase) -> Value {
    json!({"schema_version":BROKER_PHASE_SCHEMA_VERSION,"evaluation":evaluation,"phase":phase})
}

pub(crate) fn inspect_action_conn(
    conn: &Connection,
    action: ActionId,
) -> Result<Option<BrokerActionSnapshot>, StoreError> {
    type SnapshotRow = (
        String,
        i64,
        String,
        String,
        String,
        i64,
        i64,
        Option<String>,
    );
    let row:Option<SnapshotRow> = conn.query_row(
        "SELECT a.state,a.revision,b.intent_digest,e.evaluation_id,a.authority_generation,a.daemon_epoch,a.fence,d.dispatch_id
         FROM actions a JOIN broker_intents b USING(action_id)
         JOIN broker_evaluations e ON e.action_id=a.action_id
         LEFT JOIN broker_dispatches d ON d.action_id=a.action_id
         WHERE a.action_id=?1 ORDER BY e.ordinal DESC LIMIT 1",[action.to_string()],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))
    ).optional().map_err(StoreError::from_rusqlite)?;
    row.map(
        |(state, revision, digest, evaluation, authority, epoch, fence, dispatch)| {
            let (stream,sequence):(String,i64)=conn.query_row(
                "SELECT e.stream_id,e.sequence FROM broker_phase_records p JOIN events e ON e.event_id=p.event_id
                 WHERE p.action_id=?1 ORDER BY p.action_revision DESC LIMIT 1",
                [action.to_string()],|r|Ok((r.get(0)?,r.get(1)?))
            ).map_err(StoreError::from_rusqlite)?;
            Ok(BrokerActionSnapshot {
                action_id: action,
                state: crate::recovery_ops::parse_action_state(&state)?,
                revision: Revision::new(
                    u64::try_from(revision).map_err(|_| invalid("révision broker corrompue"))?,
                ),
                intent_digest: digest.parse()?,
                evaluation_id: evaluation.parse()?,
                fence: unleash_domain::LineageFence::new(
                    authority.parse()?,
                    unleash_domain::DaemonEpoch::new(
                        u64::try_from(epoch).map_err(|_| invalid("epoch broker corrompu"))?,
                    ),
                    Fence::new(u64::try_from(fence).map_err(|_| invalid("fence broker corrompu"))?),
                ),
                dispatch_id: dispatch.map(|d| d.parse()).transpose()?,
                last_event_cursor: EventCursor::new(stream.parse()?,Sequence::new(u64::try_from(sequence).map_err(|_|invalid("séquence broker corrompue"))?)),
            })
        },
    )
    .transpose()
}

pub(crate) fn read_intent(conn: &Connection, action: ActionId) -> Result<BrokerIntent, StoreError> {
    let encoded: String = conn
        .query_row(
            "SELECT intent_json FROM broker_intents WHERE action_id=?1",
            [action.to_string()],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?
        .ok_or_else(|| invalid("intention broker non engagée"))?;
    serde_json::from_str(&encoded).map_err(|_| invalid("intention broker durable illisible"))
}

fn pending_authorization_unavailable() -> StoreError {
    StoreError::EvidenceUnavailable("phase Authorizing courante indisponible".to_owned())
}

pub(crate) fn read_pending_authorization_conn(
    conn: &Connection,
    config: &StoreConfig,
    action_id: ActionId,
) -> Result<Option<(BrokerEvaluation, BrokerIntent)>, StoreError> {
    // Une ligne présente peut manquer à l'inspection si sa projection est incomplète.
    let project: Option<Option<String>> = conn
        .query_row(
            "SELECT project_id FROM actions WHERE action_id=?1",
            [action_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(project) = project else {
        return Ok(None);
    };
    let Some(action) = inspect_action_conn(conn, action_id)? else {
        let prepared:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM actions a JOIN conversation_turns t USING(action_id) WHERE a.action_id=?1 AND a.origin_kind='invocation' AND a.state='prepared' AND t.state='running' AND t.cancel_requested=0)",[action_id.to_string()],|r|r.get(0))?;
        return if prepared {
            Ok(None)
        } else {
            Err(pending_authorization_unavailable())
        };
    };
    let daemon = read_daemon_state_conn(conn)?;
    if daemon.mode != DaemonMode::Ready {
        return Err(StoreError::RecoveryInProgress(
            "daemon indisponible pour reprendre une autorisation broker".to_owned(),
        ));
    }
    let fence = LineageFence::new(
        daemon.authority_generation,
        daemon.daemon_epoch,
        if conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversation_turns WHERE action_id=?1)",
            [action_id.to_string()],
            |r| r.get::<_, bool>(0),
        )? {
            action.fence.fence
        } else {
            Fence::ZERO
        },
    );
    if action.fence != fence || action.last_event_cursor.stream_id != daemon.stream_id {
        return Err(StoreError::StaleFence {
            message: "lignée/epoch/fence de l'autorisation broker divergents".to_owned(),
        });
    }
    if action.state != ActionState::Authorizing || action.dispatch_id.is_some() {
        return Err(pending_authorization_unavailable());
    }
    let intent = read_intent(conn, action_id)?;
    validate_manifest(&intent)?;
    if intent.action_id != action_id
        || intent.project_id.map(|id| id.to_string()) != project
        || intent.intent_digest != action.intent_digest
        || intent.lineage_fence != action.fence
        || config.clock_uncertain.load(Ordering::Acquire)
        || intent.action_deadline <= config.clock.now_ms()
    {
        return Err(pending_authorization_unavailable());
    }
    let evaluation = verify_pending_authorizing_record(conn, &action, &intent)?;
    Ok(Some((evaluation, intent)))
}

fn verify_pending_authorizing_record(
    conn: &Connection,
    action: &BrokerActionSnapshot,
    intent: &BrokerIntent,
) -> Result<BrokerEvaluation, StoreError> {
    let record: Option<(String, Option<String>, String, String)> = conn
        .query_row(
            "SELECT e.evaluation_id,e.previous_evaluation_id,p.phase_json,p.phase_digest
             FROM broker_evaluations e
             JOIN broker_phase_records p ON p.action_id=e.action_id AND p.evaluation_id=e.evaluation_id
             JOIN events v ON v.event_id=p.event_id AND v.sequence=p.event_sequence
             WHERE e.action_id=?1 AND e.evaluation_id=?2 AND e.state='authorizing'
               AND p.phase_key='authorizing' AND p.action_revision=?3 AND p.event_sequence=?4
               AND v.stream_id=?5 AND v.project_id IS ?6 AND v.event_type='ActionAuthorizationRequested'
               AND v.aggregate_type='action' AND v.aggregate_id=e.action_id
               AND v.aggregate_revision=p.action_revision
               AND NOT EXISTS (SELECT 1 FROM broker_phase_records r WHERE r.action_id=e.action_id
                               AND r.evaluation_id=e.evaluation_id AND r.phase_key<>'authorizing')
               AND NOT EXISTS (SELECT 1 FROM action_dispatches d WHERE d.action_id=e.action_id)",
            params![
                action.action_id.to_string(),
                action.evaluation_id.to_string(),
                integer(action.revision.as_u64())?,
                integer(action.last_event_cursor.sequence.as_u64())?,
                action.last_event_cursor.stream_id.to_string(),
                intent.project_id.map(|id| id.to_string()),
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (evaluation_id, previous, encoded, digest) =
        record.ok_or_else(pending_authorization_unavailable)?;
    let evaluation = BrokerEvaluation {
        evaluation_id: evaluation_id.parse()?,
        previous_evaluation_id: previous.map(|id| id.parse()).transpose()?,
    };
    let phase = BrokerPhase::Authorizing {
        intent: intent.clone(),
    };
    let exact = phase_document(evaluation, &phase);
    let stored: Value = serde_json::from_str(&encoded)?;
    if stored != exact || canonical_sha256(&exact)?.as_prefixed_str() != digest {
        return Err(pending_authorization_unavailable());
    }
    Ok(evaluation)
}

#[expect(
    clippy::too_many_lines,
    reason = "The closed broker manifest is validated as one authority boundary"
)]
pub(crate) fn validate_manifest(intent: &BrokerIntent) -> Result<(), StoreError> {
    const KEYS: &[&str] = &[
        "action_id",
        "subject",
        "project_id",
        "verb",
        "resource_refs",
        "payload_digest",
        "reconcile_strategy",
        "effects_class",
        "scope_revision",
        "policy_revision",
        "lineage_fence",
        "action_deadline",
        "isolation_requirements",
        "secret_refs",
        "provenance",
    ];
    if intent.manifest.len() != KEYS.len()
        || intent.manifest.keys().any(|k| !KEYS.contains(&k.as_str()))
        || canonical_sha256(&intent.manifest)? != intent.intent_digest
    {
        return Err(invalid("manifeste broker ou digest invalide"));
    }
    let cause_ref = match intent.cause {
        BrokerCause::CommandReceipt { receipt_id } => format!("receipt:{receipt_id}"),
        BrokerCause::Event { event_id } => format!("event:{event_id}"),
        BrokerCause::Timer { .. } => return Err(invalid("producteur timer non qualifié")),
    };
    let expected_subject = match &intent.origin {
        ActionOrigin::ControlPlane {
            control_principal_id,
        } if control_principal_id == &intent.principal_id => {
            json!({"kind":"control_plane","principal_id":intent.principal_id,"cause_ref":cause_ref,"invocation_id":null,"attempt_id":null,"replay_worker_id":null,"agent_id":null,"mission_id":null,"role_version":null})
        }
        ActionOrigin::Invocation {
            invocation_id,
            attempt_id,
        } => {
            let agent = intent
                .manifest
                .get("subject")
                .and_then(|s| s.get("agent_id"))
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<unleash_domain::AgentId>().ok())
                .ok_or_else(|| invalid("agent conversation absent"))?;
            json!({"kind":"invocation","principal_id":intent.principal_id,"cause_ref":cause_ref,"invocation_id":invocation_id,"attempt_id":attempt_id,"replay_worker_id":null,"agent_id":agent,"mission_id":null,"role_version":null})
        }
        _ => {
            return Err(invalid(
                "producteur invocation/replay et parents non qualifiés",
            ));
        }
    };
    // Les métadonnées d'autorité doivent être exactement celles du manifeste haché.
    for (key, value) in [
        ("action_id", json!(intent.action_id)),
        ("subject", expected_subject),
        ("project_id", json!(intent.project_id)),
        ("payload_digest", json!(intent.payload_digest)),
        ("scope_revision", json!(intent.scope_revision)),
        ("policy_revision", json!(intent.policy_revision)),
        ("lineage_fence", json!(intent.lineage_fence)),
        ("action_deadline", json!(intent.action_deadline)),
        ("reconcile_strategy", json!(intent.reconcile_strategy)),
    ] {
        if intent.manifest.get(key) != Some(&value) {
            return Err(invalid("autorité broker divergente du manifeste"));
        }
    }
    if intent
        .manifest
        .get("verb")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Err(invalid("verbe broker absent"));
    }
    let class = intent
        .manifest
        .get("effects_class")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("classe effet broker absente"))?;
    if ![
        "local_read",
        "local_write",
        "process_exec",
        "terminal_input",
        "git_local_write",
        "git_remote",
        "connector_read",
        "connector_write",
        "browser_action",
        "model_dispatch",
        "network_egress",
    ]
    .contains(&class)
    {
        return Err(invalid("classe effet broker inconnue"));
    }
    for key in ["resource_refs", "secret_refs"] {
        if !intent.manifest.get(key).is_some_and(Value::is_array) {
            return Err(invalid("références broker invalides"));
        }
    }
    if !intent
        .manifest
        .get("isolation_requirements")
        .is_some_and(Value::is_object)
        || !intent
            .manifest
            .get("provenance")
            .is_some_and(Value::is_object)
    {
        return Err(invalid("exigences/provenance broker absentes"));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum GitRefResource<'a> {
    GitRef { repo: &'a str, ref_name: &'a str },
}

fn git_ref_resource_key(intent: &BrokerIntent) -> Result<String, StoreError> {
    let resources = intent
        .manifest
        .get("resource_refs")
        .ok_or_else(|| invalid("cible Git absente"))?;
    let [GitRefResource::GitRef { repo, ref_name }] =
        <[GitRefResource<'_>; 1]>::deserialize(resources)
            .map_err(|_| invalid("une ref Git locale exacte est requise"))?;
    let path = Path::new(repo);
    if !path.is_absolute()
        || repo.contains('\0')
        || path.components().any(|part| part == Component::ParentDir)
        || path.components().collect::<PathBuf>().as_os_str() != path.as_os_str()
        || !is_worktree_branch_ref(ref_name)
        || ref_name.contains(':')
    {
        return Err(invalid("dépôt ou ref Git non normalisé"));
    }
    // Clé produite pour une ref Git par NormalizedResourceRef::as_sanitized_label.
    Ok(format!("git:{repo}:{ref_name}"))
}

fn resolve_control_lease(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    intent: &BrokerIntent,
) -> Result<Option<String>, StoreError> {
    if matches!(intent.origin, ActionOrigin::Invocation { .. }) {
        return crate::conversation_turns::broker::validate_intent(tx, daemon, now, intent);
    }
    let fence = intent.lineage_fence.fence;
    let stale = || StoreError::StaleFence {
        message: "le fence de contrôle ne correspond pas au bail courant de l'action".to_owned(),
    };
    if intent.manifest.get("verb").and_then(Value::as_str) != Some("git.update_ref") {
        if fence != Fence::ZERO {
            return Err(stale());
        }
        return Ok(None);
    }
    if intent.manifest.get("effects_class").and_then(Value::as_str) != Some("git_local_write") {
        return Err(invalid("classe d'effet incorrecte pour la ref Git"));
    }
    let key = git_ref_resource_key(intent)?;
    let authority = daemon.authority_generation.to_string();
    let owner = intent.action_id.to_string();
    if fence == Fence::ZERO {
        let reserved: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM resource_leases
             WHERE authority_generation=?1 AND resource_kind='git_ref'
               AND state IN ('held','suspect','reconciling')
               AND (resource_key=?2 OR (owner_type='action' AND owner_id=?3)))",
            params![authority, key, owner],
            |row| row.get(0),
        )?;
        if reserved {
            return Err(stale());
        }
        return Ok(None);
    }
    // REQ-GIT-005 : dès la deuxième phase, le bail vivant doit aussi être celui engagé sur l'action.
    let lease_id: Option<String> = tx
        .query_row(
            "SELECT l.lease_id FROM resource_leases l
             JOIN resource_fences f USING (authority_generation, resource_kind, resource_key)
             LEFT JOIN actions a ON a.action_id=?3
             WHERE l.authority_generation=?1 AND l.resource_kind='git_ref' AND l.resource_key=?2
               AND l.owner_type='action' AND l.owner_id=?3 AND l.daemon_epoch=?4
               AND l.boot_identity=?5 AND l.fence=?6 AND f.last_fence=l.fence
               AND l.state='held' AND l.expires_at_ms>?7
               AND (a.action_id IS NULL OR (a.resource_lease_id=l.lease_id AND a.fence=l.fence))",
            params![
                authority,
                key,
                owner,
                integer(daemon.daemon_epoch.as_u64())?,
                daemon.boot_identity,
                integer(fence.as_u64())?,
                now.as_i64(),
            ],
            |row| row.get(0),
        )
        .optional()?;
    lease_id.map(Some).ok_or_else(stale)
}

fn validate_live_intent(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    intent: &BrokerIntent,
) -> Result<(), StoreError> {
    validate_live_intent_for_phase(tx, daemon, now, intent, false, None).map(|_| ())
}

fn validate_service_intent(
    tx: &Transaction<'_>,
    intent: &BrokerIntent,
    service_launch: Option<&crate::provider_service_launch::ServiceLaunchPhaseAccess>,
) -> Result<(), StoreError> {
    if let Some(service_launch) = service_launch {
        service_launch.validate_intent(intent)
    } else {
        crate::provider_service_launch::reject_unqualified_intent(tx, intent)
    }
}

fn validate_live_intent_for_phase(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    intent: &BrokerIntent,
    connect_authorized: bool,
    service_launch: Option<&crate::provider_service_launch::ServiceLaunchPhaseAccess>,
) -> Result<Option<String>, StoreError> {
    validate_service_intent(tx, intent, service_launch)?;
    crate::backup_requests::validate_backup_intent_tx(tx, daemon, intent)?;
    if !connect_authorized && !crate::provider_probe_connect::validate_intent(tx, intent)? {
        crate::provider_probes::validate_intent(tx, daemon, intent)?;
    }
    crate::terminal_allocations::validate_intent(tx, daemon, now, intent)?;
    crate::integration_preparation::validate_broker_intent(tx, daemon, now, intent)?;
    if daemon.mode != DaemonMode::Ready {
        return Err(StoreError::RecoveryInProgress(
            "daemon indisponible pour dispatch broker".to_owned(),
        ));
    }
    if intent.lineage_fence.authority_generation != daemon.authority_generation
        || intent.lineage_fence.epoch != daemon.daemon_epoch
    {
        return Err(StoreError::StaleFence {
            message: "lignée/epoch/fence de contrôle divergent".to_owned(),
        });
    }
    let resource_lease_id = resolve_control_lease(tx, daemon, now, intent)?;
    if intent.action_deadline.as_i64() <= now.as_i64() {
        return Err(invalid("deadline broker expirée"));
    }
    let actor: Option<String> = tx
        .query_row(
            "SELECT actor_id FROM principals WHERE principal_id=?1 AND state='active'",
            [intent.principal_id.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;
    let actor = actor.ok_or_else(|| invalid("principal broker absent ou inactif"))?;
    ensure_subject_not_blocked_tx(
        tx,
        SubjectKind::Actor,
        intent.principal_id.as_str(),
        intent.project_id,
    )
    .map_err(|err| match err {
        StoreError::CapabilityDenied { reason, .. } => StoreError::CapabilityDenied {
            reason,
            message: "principal broker suspendu ou révoqué".to_owned(),
        },
        other => other,
    })?;
    if actor != intent.principal_id.as_str() {
        ensure_subject_not_blocked_tx(tx, SubjectKind::Actor, &actor, intent.project_id).map_err(
            |err| match err {
                StoreError::CapabilityDenied { reason, .. } => StoreError::CapabilityDenied {
                    reason,
                    message: "acteur broker suspendu ou révoqué".to_owned(),
                },
                other => other,
            },
        )?;
    }
    ensure_scope_not_frozen_tx(tx, intent.project_id, None, None)?;
    let scope: i64 = if let Some(project) = intent.project_id {
        tx.query_row(
            "SELECT revision FROM projects WHERE project_id=?1 AND state='active'",
            [project.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?
        .ok_or_else(|| invalid("projet broker absent ou inactif"))?
    } else {
        tx.query_row("SELECT COALESCE((SELECT revision FROM settings WHERE scope_kind='user' AND scope_id='default'),0)",[],|r|r.get(0)).map_err(StoreError::from_rusqlite)?
    };
    if scope != integer(intent.scope_revision.as_u64())? {
        return Err(invalid("révision du scope broker périmée"));
    }
    let valid_cause = match intent.cause {
        BrokerCause::CommandReceipt { receipt_id } => tx.query_row(
            "SELECT COUNT(*) FROM command_receipts c WHERE receipt_id=?1 AND actor_id=?2
             AND authority_generation=?3 AND state IN ('accepted','completed') AND response_state='full'
             AND EXISTS (SELECT 1 FROM events e WHERE e.causation_receipt_id=c.receipt_id
                 AND e.stream_id=?4 AND e.actor_id=?2 AND e.project_id IS ?5)
             AND NOT EXISTS (SELECT 1 FROM events e WHERE e.causation_receipt_id=c.receipt_id AND e.project_id IS NOT ?5)",
            params![receipt_id.to_string(), actor, daemon.authority_generation.to_string(), daemon.stream_id.to_string(), intent.project_id.map(|p|p.to_string())],
            |r| r.get::<_, i64>(0),
        ),
        BrokerCause::Event {event_id}=>tx.query_row("SELECT COUNT(*) FROM events WHERE event_id=?1 AND stream_id=?2 AND actor_id=?3 AND payload_state='full' AND project_id IS ?4",params![event_id.to_string(),daemon.stream_id.to_string(),actor,intent.project_id.map(|p|p.to_string())],|r|r.get::<_,i64>(0)),
        BrokerCause::Timer {..}=>return Err(invalid("producteur timer non qualifié")),
    }.map_err(StoreError::from_rusqlite)?;
    if valid_cause != 1 {
        return Err(invalid("cause durable broker absente ou non attribuée"));
    }
    Ok(resource_lease_id)
}

fn policy_snapshot(
    tx: &Transaction<'_>,
    intent: &BrokerIntent,
) -> Result<(String, Sha256Digest), StoreError> {
    let summary = read_policy_summary_conn(tx, intent.project_id)?;
    let revision = summary
        .global_policy
        .as_ref()
        .map_or(0, |p| p.revision.as_u64())
        .max(
            summary
                .project_policy
                .as_ref()
                .map_or(0, |p| p.revision.as_u64()),
        );
    if revision != intent.policy_revision.as_u64() {
        return Err(invalid("révision de politique broker périmée"));
    }
    let value = crate::policies_secrets::engaged_policy_document(&summary);
    Ok((serde_json::to_string(&value)?, canonical_sha256(&value)?))
}

fn require_policy_unchanged(
    tx: &Transaction<'_>,
    intent: &BrokerIntent,
    evaluation: BrokerEvaluation,
) -> Result<(), StoreError> {
    let (_, digest) = policy_snapshot(tx, intent)?;
    let stored:String=tx.query_row("SELECT policy_snapshot_hash FROM broker_evaluations WHERE evaluation_id=?1 AND action_id=?2",params![evaluation.evaluation_id.to_string(),intent.action_id.to_string()],|r|r.get(0)).map_err(StoreError::from_rusqlite)?;
    if stored != digest.as_prefixed_str() {
        return Err(invalid(
            "politique ou configuration Guard changée depuis intention",
        ));
    }
    Ok(())
}

fn validate_decision(
    intent: &BrokerIntent,
    evaluation: BrokerEvaluation,
    now: TimestampMs,
    decision: &BrokerAuthorizationDecision,
) -> Result<(), StoreError> {
    if decision.from_cache || decision.source_evaluation_id.is_some() {
        return Err(invalid(
            "provenance et TTL de cache non attestés au port durable",
        ));
    }
    if decision.action_id != intent.action_id
        || decision.evaluation_id != evaluation.evaluation_id
        || decision.payload_digest != intent.payload_digest
        || decision.scope_revision != intent.scope_revision
        || decision.policy_revision != intent.policy_revision
        || decision.decision_ref.is_empty()
        || decision
            .expiry
            .is_some_and(|expiry| expiry.as_i64() <= now.as_i64())
        || decision.from_cache != decision.source_evaluation_id.is_some()
    {
        return Err(invalid("décision broker divergente ou expirée"));
    }
    Ok(())
}

fn check_expected(
    current: Option<&BrokerActionSnapshot>,
    expected: Revision,
) -> Result<Revision, StoreError> {
    let revision = current.map_or(Revision::INITIAL, |r| r.revision);
    if revision != expected {
        return Err(StoreError::RevisionConflict {
            current_revision: revision,
            expected_revision: expected,
            command_id: None,
        });
    }
    let next = revision
        .as_u64()
        .checked_add(1)
        .ok_or_else(|| invalid("révision broker débordée"))?;
    integer(next)?;
    Ok(Revision::new(next))
}

#[derive(Default)]
struct PhaseAccess<'a> {
    terminal_proof: Option<&'a crate::terminal_allocations::TerminalObservationProof>,
    connect_access: Option<crate::provider_probe_connect::ConnectPhaseAccess<'a>>,
    transport_observation: Option<TransportObservation<'a>>,
    service_launch: Option<&'a crate::provider_service_launch::ServiceLaunchPhaseAccess>,
    service_launch_evidence: Option<ServiceLaunchEvidence<'a>>,
    managed_generation:
        Option<&'a crate::provider_probe_generation::dispatch::ManagedGenerationDispatchBinding>,
    managed_generation_observation: Option<ManagedGenerationObservationAccess<'a>>,
}

/// Preuve locale d'une observation de lancement de service, apportée par le port dédié.
#[derive(Clone, Copy)]
pub(crate) enum ServiceLaunchEvidence<'a> {
    /// Hôte et enfant attestés par le socket de contrôle privé.
    Attested(&'a crate::ProviderServiceLaunchAttestation),
    /// Aucun processus lancé : refus certain, sans effet à réconcilier (REQ-MODEL-015).
    Refused(&'a crate::ProviderServiceLaunchRefusalRecord),
}

/// Issue d'une génération managée, validée par son port d'observation dédié (REQ-MODEL-015).
#[derive(Clone, Copy)]
pub(crate) struct ManagedGenerationObservationAccess<'a> {
    /// Dispatch durable corrélé à l'issue.
    pub(crate) dispatch_id: DispatchId,
    /// Issue contrôlée par le port dédié.
    pub(crate) outcome: ManagedGenerationObservationOutcome<'a>,
}

#[derive(Clone, Copy)]
pub(crate) enum ManagedGenerationObservationOutcome<'a> {
    /// Fait natif d'un succès observé.
    Success(&'a crate::provider_probe_generation::dispatch::ManagedGenerationObservation),
    /// L'effet reste à réconcilier.
    OutcomeUnknown,
    /// Le permis a expiré avant d'être pris par l'exécuteur.
    ExpiredBeforeExchange,
}

/// Engage la phase d'observation d'un dispatch de génération managée.
///
/// Seul ce port admet une phase `Observation` pour ce type de dispatch ; le port générique la
/// refuse. Un succès exige le fait natif exact ; un échec avant échange repose sur le refus
/// du permis vérifié par le port dédié ; une issue inconnue demeure à réconcilier.
pub(crate) fn commit_managed_generation_observation_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &BrokerPhaseRequest,
    observation: ManagedGenerationObservationAccess<'_>,
) -> Result<BrokerPhaseCommit, StoreError> {
    let BrokerPhase::Observation { receipt, .. } = &request.phase else {
        return Err(invalid("observation de génération managée attendue"));
    };
    let (state, digest) = match observation.outcome {
        ManagedGenerationObservationOutcome::Success(native) => {
            (ActionState::ObservedSuccess, Some(native.outcome_digest))
        }
        ManagedGenerationObservationOutcome::OutcomeUnknown => (ActionState::OutcomeUnknown, None),
        ManagedGenerationObservationOutcome::ExpiredBeforeExchange => {
            (ActionState::ObservedFailure, None)
        }
    };
    if receipt.dispatch_id != observation.dispatch_id
        || receipt.state != state
        || receipt.output_digest != digest
    {
        return Err(invalid("observation de génération managée divergente"));
    }
    commit_phase_tx_inner(
        tx,
        config,
        now,
        request,
        PhaseAccess {
            managed_generation_observation: Some(observation),
            ..PhaseAccess::default()
        },
    )
}

pub(crate) fn commit_phase_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &BrokerPhaseRequest,
) -> Result<BrokerPhaseCommit, StoreError> {
    commit_phase_tx_inner(tx, config, now, request, PhaseAccess::default())
}

pub(crate) fn commit_managed_generation_dispatch_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &BrokerPhaseRequest,
    binding: &crate::provider_probe_generation::dispatch::ManagedGenerationDispatchBinding,
) -> Result<BrokerPhaseCommit, StoreError> {
    if !matches!(&request.phase, BrokerPhase::Dispatch { action_id, decision, .. }
        if *action_id == binding.action_id && decision.fallback_policy_ref.is_none())
    {
        return Err(invalid("dispatch génération hors autorité locale"));
    }
    commit_phase_tx_inner(
        tx,
        config,
        now,
        request,
        PhaseAccess {
            managed_generation: Some(binding),
            ..PhaseAccess::default()
        },
    )
}

pub(crate) fn commit_service_launch_phase_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &BrokerPhaseRequest,
    service_launch: &crate::provider_service_launch::ServiceLaunchPhaseAccess,
) -> Result<BrokerPhaseCommit, StoreError> {
    let initial_evaluation = match &request.phase {
        BrokerPhase::Authorizing { .. } => request.expected_revision == Revision::INITIAL,
        BrokerPhase::Authorization {
            cause: BrokerAuthorizationCause::Evaluation,
            ..
        } => request.expected_revision == Revision::new(1),
        _ => false,
    };
    if !initial_evaluation || request.evaluation.previous_evaluation_id.is_some() {
        return Err(invalid(
            "phase de l'évaluation initiale du service invalide",
        ));
    }
    commit_phase_tx_inner(
        tx,
        config,
        now,
        request,
        PhaseAccess {
            service_launch: Some(service_launch),
            ..PhaseAccess::default()
        },
    )
}

pub(crate) fn commit_service_launch_dispatch_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &BrokerPhaseRequest,
    service_launch: &crate::provider_service_launch::ServiceLaunchPhaseAccess,
) -> Result<BrokerPhaseCommit, StoreError> {
    if !matches!(request.phase, BrokerPhase::Dispatch { .. })
        || request.expected_revision != Revision::new(2)
        || request.evaluation.previous_evaluation_id.is_some()
    {
        return Err(invalid("marqueur de lancement du service invalide"));
    }
    commit_phase_tx_inner(
        tx,
        config,
        now,
        request,
        PhaseAccess {
            service_launch: Some(service_launch),
            ..PhaseAccess::default()
        },
    )
}

pub(crate) fn commit_service_launch_observation_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &BrokerPhaseRequest,
    service_launch: &crate::provider_service_launch::ServiceLaunchPhaseAccess,
    evidence: Option<ServiceLaunchEvidence<'_>>,
) -> Result<BrokerPhaseCommit, StoreError> {
    let BrokerPhase::Observation { receipt, .. } = &request.phase else {
        return Err(invalid("observation de lancement attendue"));
    };
    let (state, digest) = match evidence {
        Some(ServiceLaunchEvidence::Attested(proof)) => {
            (ActionState::ObservedSuccess, Some(canonical_sha256(proof)?))
        }
        Some(ServiceLaunchEvidence::Refused(record)) => (
            ActionState::ObservedFailure,
            Some(canonical_sha256(record)?),
        ),
        None => (ActionState::OutcomeUnknown, None),
    };
    if receipt.state != state || receipt.output_digest != digest {
        return Err(invalid("observation de lancement divergente"));
    }
    commit_phase_tx_inner(
        tx,
        config,
        now,
        request,
        PhaseAccess {
            service_launch: Some(service_launch),
            service_launch_evidence: evidence,
            ..PhaseAccess::default()
        },
    )
}

pub(crate) fn commit_terminal_observation_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &BrokerPhaseRequest,
    proof: &crate::terminal_allocations::TerminalObservationProof,
) -> Result<BrokerPhaseCommit, StoreError> {
    commit_phase_tx_inner(
        tx,
        config,
        now,
        request,
        PhaseAccess {
            terminal_proof: Some(proof),
            ..PhaseAccess::default()
        },
    )
}

pub(crate) fn commit_connect_phase_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &BrokerPhaseRequest,
    permission: &crate::provider_probe_connect::ConnectPhasePermission,
) -> Result<BrokerPhaseCommit, StoreError> {
    commit_phase_tx_inner(
        tx,
        config,
        now,
        request,
        PhaseAccess {
            connect_access: Some(crate::provider_probe_connect::ConnectPhaseAccess::Live(
                permission,
            )),
            ..PhaseAccess::default()
        },
    )
}

pub(crate) fn commit_inventory_phase_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &BrokerPhaseRequest,
    permission: &crate::provider_probe_inventory::InventoryPhasePermission,
) -> Result<BrokerPhaseCommit, StoreError> {
    commit_phase_tx_inner(
        tx,
        config,
        now,
        request,
        PhaseAccess {
            connect_access: Some(
                crate::provider_probe_connect::ConnectPhaseAccess::InventoryLive(permission),
            ),
            ..PhaseAccess::default()
        },
    )
}

#[derive(Clone, Copy)]
pub(crate) enum TransportObservation<'a> {
    Connect(&'a crate::provider_probe_connect_observation::ConnectObservationPermission),
    Inventory(&'a crate::provider_probe_inventory_observation::InventoryObservationPermission),
}

pub(crate) fn commit_transport_observation_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &BrokerPhaseRequest,
    observation: TransportObservation<'_>,
) -> Result<BrokerPhaseCommit, StoreError> {
    use crate::provider_probe_connect::ConnectPhaseAccess;
    let access = match &observation {
        TransportObservation::Connect(proof) => ConnectPhaseAccess::Observation(proof.permission()),
        TransportObservation::Inventory(proof) => {
            ConnectPhaseAccess::InventoryObservation(proof.permission())
        }
    };
    commit_phase_tx_inner(
        tx,
        config,
        now,
        request,
        PhaseAccess {
            connect_access: Some(access),
            transport_observation: Some(observation),
            ..PhaseAccess::default()
        },
    )
}

/// Canonical immutable phase replay lookup shared with specialized preflights.
/// The caller must validate its own authority and forbid dispatch replay first.
pub(crate) fn lookup_phase_record(
    conn: &Connection,
    daemon: &DaemonStateRow,
    request: &BrokerPhaseRequest,
) -> Result<Option<BrokerPhaseCommit>, StoreError> {
    let action = request.phase.action_id();
    let exact = phase_document(request.evaluation, &request.phase);
    let digest = canonical_sha256(&exact)?;
    let key = phase_key(&request.phase);
    let prior:Option<(String,i64,i64)>=conn.query_row("SELECT phase_digest,action_revision,event_sequence FROM broker_phase_records WHERE action_id=?1 AND evaluation_id=?2 AND phase_key=?3",params![action.to_string(),request.evaluation.evaluation_id.to_string(),key],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(StoreError::from_rusqlite)?;
    prior
        .map(|(stored, revision, sequence)| {
            if stored != digest.as_prefixed_str() {
                return Err(invalid("phase broker divergente pour identité existante"));
            }
            Ok(BrokerPhaseCommit {
                action_id: action,
                revision: Revision::new(
                    u64::try_from(revision).map_err(|_| invalid("révision de phase négative"))?,
                ),
                event_cursor: EventCursor::new(
                    daemon.stream_id,
                    Sequence::new(
                        u64::try_from(sequence)
                            .map_err(|_| invalid("séquence de phase négative"))?,
                    ),
                ),
                replayed: true,
            })
        })
        .transpose()
}

/// Résout la phase avant toute I/O ; un dispatch durable n'est jamais acquitté une seconde fois.
#[expect(
    clippy::too_many_lines,
    reason = "Algorithme writer fermé : identité, rejeu, CAS et quatre phases atomiques"
)]
fn commit_phase_tx_inner(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    now: TimestampMs,
    request: &BrokerPhaseRequest,
    access: PhaseAccess<'_>,
) -> Result<BrokerPhaseCommit, StoreError> {
    let PhaseAccess {
        terminal_proof,
        connect_access,
        transport_observation,
        service_launch,
        service_launch_evidence,
        managed_generation,
        managed_generation_observation,
    } = access;
    let daemon = read_daemon_state_tx(tx)?;
    if daemon.authority_generation != request.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: request.authority_generation,
            command_id: None,
        });
    }
    let action = request.phase.action_id();
    let action_authority: Option<String> = tx
        .query_row(
            "SELECT authority_generation FROM actions WHERE action_id=?1",
            [action.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(StoreError::from_rusqlite)?;
    if let Some(authority) = action_authority {
        let authority = authority.parse()?;
        if authority != daemon.authority_generation {
            return Err(StoreError::StaleAuthorityGeneration {
                expected: daemon.authority_generation,
                actual: authority,
                command_id: None,
            });
        }
    }
    let connect_authorized = crate::provider_probe_connect::guard_phase_access(
        tx,
        &daemon,
        now,
        &request.phase,
        connect_access,
    )?;
    crate::provider_probes::validate_incarnation(tx, &daemon, action)?;
    crate::terminal_allocations::validate_incarnation(tx, &daemon, action)?;
    if matches!(request.phase, BrokerPhase::Observation { .. }) {
        crate::provider_probe_generation::dispatch::reject_generic_observation(
            tx,
            action,
            managed_generation_observation.is_some(),
        )?;
    }
    if matches!(request.phase, BrokerPhase::Dispatch { .. }) {
        let markers: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM action_dispatches WHERE action_id=?1",
                [action.to_string()],
                |r| r.get(0),
            )
            .map_err(StoreError::from_rusqlite)?;
        if markers != 0 {
            return Err(invalid(
                "dispatch déjà durable : réconciliation obligatoire",
            ));
        }
    }
    let key = phase_key(&request.phase);
    let exact = phase_document(request.evaluation, &request.phase);
    let digest = canonical_sha256(&exact)?;
    if let Some(replayed) = lookup_phase_record(tx, &daemon, request)? {
        match &request.phase {
            BrokerPhase::Authorizing { intent } => {
                validate_service_intent(tx, intent, service_launch)?;
            }
            BrokerPhase::Authorization { .. } | BrokerPhase::Observation { .. } => {
                let intent = read_intent(tx, action)?;
                validate_service_intent(tx, &intent, service_launch)?;
            }
            BrokerPhase::Dispatch { .. } => {}
        }
        return Ok(replayed);
    }
    crate::terminal_allocations::guard_observation(tx, &request.phase, terminal_proof)?;
    let current = inspect_action_conn(tx, action)?;
    let revision = check_expected(current.as_ref(), request.expected_revision)?;
    let intent = if let BrokerPhase::Authorizing { intent } = &request.phase {
        intent.clone()
    } else {
        read_intent(tx, action)?
    };
    validate_manifest(&intent)?;
    if intent_digest(&request.phase) != intent.intent_digest {
        return Err(invalid("digest intention broker divergent"));
    }
    let mut transport_completion = None;
    let (state, event_name, extra) = match &request.phase {
        BrokerPhase::Authorizing { .. } => {
            let resource_lease_id = validate_live_intent_for_phase(
                tx,
                &daemon,
                now,
                &intent,
                connect_authorized,
                service_launch,
            )?;
            let (snapshot, policy_hash) = policy_snapshot(tx, &intent)?;
            let ordinal = if let Some(prior) = current.as_ref() {
                if prior.intent_digest != intent.intent_digest
                    || prior.state != ActionState::Authorizing
                    || request.evaluation.previous_evaluation_id != Some(prior.evaluation_id)
                {
                    return Err(invalid("chaîne de réévaluation broker invalide"));
                }
                let (state,backoff,ordinal):(String,Option<i64>,i64)=tx.query_row("SELECT state,retry_not_before_ms,ordinal FROM broker_evaluations WHERE evaluation_id=?1",[prior.evaluation_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(StoreError::from_rusqlite)?;
                if state != "retryable" || backoff.is_none_or(|at| at > now.as_i64()) {
                    return Err(invalid("résultat retryable durable et backoff requis"));
                }
                ordinal
                    .checked_add(1)
                    .ok_or_else(|| invalid("ordinal évaluation débordé"))?
            } else {
                if request.evaluation.previous_evaluation_id.is_some() {
                    return Err(invalid("prédécesseur inattendu pour première évaluation"));
                }
                if let ActionOrigin::Invocation {
                    invocation_id,
                    attempt_id,
                } = intent.origin
                {
                    let changed=tx.execute("UPDATE actions SET state='authorizing',revision=?2 WHERE action_id=?1 AND origin_kind='invocation' AND invocation_id=?3 AND attempt_id=?4 AND state='prepared' AND payload_hash=?5 AND resource_lease_id IS ?6",
                    params![action.to_string(),integer(revision.as_u64())?,invocation_id.to_string(),attempt_id.to_string(),intent.payload_digest.to_string(),resource_lease_id])?;
                    if changed != 1 {
                        return Err(invalid("conversation prepared action mismatch"));
                    }
                } else {
                    tx.execute(
                    "INSERT INTO actions (action_id,origin_kind,control_principal_id,action_type,
                     payload_hash,policy_revision,resource_lease_id,authority_generation,daemon_epoch,
                     fence,state,reconcile_strategy,revision,created_at_ms,project_id,scope_key)
                     VALUES (?1,'control_plane',?2,?3,?4,?5,?6,?7,?8,?9,'authorizing',?10,?11,?12,?13,?14)",
                    params![
                        action.to_string(),
                        intent.principal_id.as_str(),
                        intent.manifest.get("verb").and_then(Value::as_str),
                        intent.payload_digest.as_prefixed_str(),
                        integer(intent.policy_revision.as_u64())?,
                        resource_lease_id,
                        daemon.authority_generation.to_string(),
                        integer(daemon.daemon_epoch.as_u64())?,
                        integer(intent.lineage_fence.fence.as_u64())?,
                        intent.reconcile_strategy.to_string(),
                        integer(revision.as_u64())?,
                        now.as_i64(),
                        intent.project_id.map(|p| p.to_string()),
                        intent.project_id.map_or_else(|| "global".to_owned(), |p| p.to_string()),
                    ],
                )?;
                }
                tx.execute("INSERT INTO broker_intents (action_id,intent_digest,intent_json,created_at_ms) VALUES (?1,?2,?3,?4)",params![action.to_string(),intent.intent_digest.as_prefixed_str(),serde_json::to_string(&intent)?,now.as_i64()]).map_err(StoreError::from_rusqlite)?;
                1
            };
            tx.execute("INSERT INTO broker_evaluations (evaluation_id,action_id,previous_evaluation_id,ordinal,policy_snapshot_json,policy_snapshot_hash,state) VALUES (?1,?2,?3,?4,?5,?6,'authorizing')",params![request.evaluation.evaluation_id.to_string(),action.to_string(),request.evaluation.previous_evaluation_id.map(|p|p.to_string()),ordinal,snapshot,policy_hash.as_prefixed_str()]).map_err(StoreError::from_rusqlite)?;
            (
                ActionState::Authorizing,
                "ActionAuthorizationRequested",
                json!({}),
            )
        }
        BrokerPhase::Authorization { outcome, cause, .. } => {
            let current = current
                .as_ref()
                .ok_or_else(|| invalid("action broker absente"))?;
            validate_live_intent_for_phase(
                tx,
                &daemon,
                now,
                &intent,
                connect_authorized,
                service_launch,
            )?;
            let human_approval_phase2 = match cause {
                BrokerAuthorizationCause::Evaluation => {
                    require_current_evaluation(tx, current, request.evaluation)?;
                    require_policy_unchanged(tx, &intent, request.evaluation)?;
                    let evaluation_state: String = tx
                        .query_row(
                            "SELECT state FROM broker_evaluations WHERE evaluation_id=?1",
                            [request.evaluation.evaluation_id.to_string()],
                            |r| r.get(0),
                        )
                        .map_err(StoreError::from_rusqlite)?;
                    if current.state != ActionState::Authorizing
                        || evaluation_state != "authorizing"
                    {
                        return Err(invalid("évaluation broker déjà terminée"));
                    }
                    false
                }
                BrokerAuthorizationCause::HumanApproval {
                    actor_id,
                    decision_receipt_id,
                    decision_command_digest,
                    approval_scope,
                } => {
                    if current.state != ActionState::Authorized {
                        return Err(invalid(
                            "approbation humaine requise avant autorisation Phase 2",
                        ));
                    }
                    if request.evaluation.previous_evaluation_id != Some(current.evaluation_id)
                        || request.evaluation.evaluation_id == current.evaluation_id
                    {
                        return Err(invalid("chaîne d'évaluation Phase 2 invalide"));
                    }
                    let dup_eval: i64 = tx
                        .query_row(
                            "SELECT COUNT(*) FROM broker_evaluations WHERE evaluation_id=?1",
                            [request.evaluation.evaluation_id.to_string()],
                            |r| r.get(0),
                        )
                        .map_err(StoreError::from_rusqlite)?;
                    if dup_eval != 0 {
                        return Err(invalid("évaluation Phase 2 déjà enregistrée"));
                    }
                    let (e1_state, e1_prev, e1_ordinal): (String, Option<String>, i64) = tx
                        .query_row(
                            "SELECT state, previous_evaluation_id, ordinal FROM broker_evaluations WHERE evaluation_id=?1 AND action_id=?2",
                            params![current.evaluation_id.to_string(), action.to_string()],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .map_err(StoreError::from_rusqlite)?;
                    if e1_state != "approval_required" {
                        return Err(invalid(
                            "évaluation Phase 1 n'est pas en attente d'approbation",
                        ));
                    }
                    let phase1_eval = BrokerEvaluation {
                        evaluation_id: current.evaluation_id,
                        previous_evaluation_id: e1_prev.map(|id| id.parse()).transpose()?,
                    };
                    require_policy_unchanged(tx, &intent, phase1_eval)?;
                    let approved_row: Option<ApprovedPhase2Row> = tx
                        .query_row(
                            "SELECT r.resolution_id, r.approval_scope, r.payload_digest, r.decided_by_actor, a.approval_scope, a.authorization_ref, c.command_type, c.state, c.command_digest
                             FROM approval_resolutions r
                             JOIN actions a ON a.action_id = r.action_id
                             JOIN command_receipts c ON c.receipt_id = r.command_receipt_id
                             WHERE r.action_id = ?1
                               AND r.command_receipt_id = ?2
                               AND r.decision = 'approve'
                             ORDER BY r.action_revision_after DESC LIMIT 1",
                            params![action.to_string(), decision_receipt_id.to_string()],
                            |r| {
                                Ok(ApprovedPhase2Row {
                                    resolution_id: r.get(0)?,
                                    stored_scope: r.get(1)?,
                                    stored_payload_digest: r.get(2)?,
                                    stored_actor: r.get(3)?,
                                    action_scope: r.get(4)?,
                                    action_auth_ref: r.get(5)?,
                                    cmd_type: r.get(6)?,
                                    cmd_state: r.get(7)?,
                                    cmd_digest: r.get(8)?,
                                })
                            },
                        )
                        .optional()
                        .map_err(StoreError::from_rusqlite)?;
                    let Some(ApprovedPhase2Row {
                        resolution_id,
                        stored_scope,
                        stored_payload_digest,
                        stored_actor,
                        action_scope,
                        action_auth_ref,
                        cmd_type,
                        cmd_state,
                        cmd_digest,
                    }) = approved_row
                    else {
                        return Err(invalid(
                            "reçu durable ResolveActionApproval absent pour résolution Phase 2",
                        ));
                    };
                    if stored_scope != approval_scope.to_string()
                        || action_scope.as_deref() != Some(stored_scope.as_str())
                        || stored_payload_digest != intent.payload_digest.as_prefixed_str()
                        || stored_actor != actor_id.as_str()
                        || action_auth_ref.as_deref() != Some(resolution_id.as_str())
                        || cmd_type != "ResolveActionApproval"
                        || cmd_state != "completed"
                        || cmd_digest != decision_command_digest.as_prefixed_str()
                    {
                        return Err(invalid(
                            "reçu ResolveActionApproval discordant pour résolution Phase 2",
                        ));
                    }
                    let next_ordinal = e1_ordinal
                        .checked_add(1)
                        .ok_or_else(|| invalid("ordinal évaluation Phase 2 débordé"))?;
                    let (snapshot, policy_hash) = policy_snapshot(tx, &intent)?;
                    tx.execute(
                        "INSERT INTO broker_evaluations (evaluation_id,action_id,previous_evaluation_id,ordinal,policy_snapshot_json,policy_snapshot_hash,state) VALUES (?1,?2,?3,?4,?5,?6,'authorizing')",
                        params![
                            request.evaluation.evaluation_id.to_string(),
                            action.to_string(),
                            current.evaluation_id.to_string(),
                            next_ordinal,
                            snapshot,
                            policy_hash.as_prefixed_str(),
                        ],
                    )
                    .map_err(StoreError::from_rusqlite)?;
                    true
                }
            };
            let (state, eval_state, backoff, event_name) = match outcome {
                BrokerAuthorizationOutcome::Authorized { decision } => {
                    validate_decision(&intent, request.evaluation, now, decision)?;
                    tx.execute(
                        "UPDATE actions SET state='authorized',authorization_ref=?2 WHERE action_id=?1",
                        params![action.to_string(), decision.decision_ref],
                    )
                    .map_err(StoreError::from_rusqlite)?;
                    (
                        ActionState::Authorized,
                        "authorized",
                        None,
                        "ActionAuthorized",
                    )
                }
                BrokerAuthorizationOutcome::ApprovalRequired {
                    action_id,
                    approval_scope,
                    decision_ref,
                    ..
                } => {
                    if human_approval_phase2 {
                        return Err(invalid(
                            "nouvelle attente approbation interdite après disposition humaine",
                        ));
                    }
                    if *action_id != action || decision_ref.is_empty() {
                        return Err(invalid("attente approbation divergente"));
                    }
                    tx.execute(
                        "UPDATE actions SET approval_scope = ?2 WHERE action_id = ?1",
                        params![action.to_string(), approval_scope.to_string()],
                    )
                    .map_err(StoreError::from_rusqlite)?;
                    (
                        ActionState::ApprovalRequired,
                        "approval_required",
                        None,
                        "ActionApprovalRequired",
                    )
                }
                BrokerAuthorizationOutcome::Failed { failure } => {
                    if failure.retry_class == RetryClass::Never {
                        if human_approval_phase2 {
                            tx.execute(
                                "UPDATE actions SET authorization_ref=NULL WHERE action_id=?1",
                                [action.to_string()],
                            )
                            .map_err(StoreError::from_rusqlite)?;
                        }
                        (
                            ActionState::Denied,
                            "denied",
                            None,
                            "ActionAuthorizationDenied",
                        )
                    } else {
                        let retryable = failure.retry_class == RetryClass::AfterBackoff;
                        if retryable != failure.retry_not_before_ms.is_some() {
                            return Err(invalid("classe de reprise/backoff broker incohérents"));
                        }
                        (
                            if human_approval_phase2 {
                                ActionState::Authorized
                            } else {
                                ActionState::Authorizing
                            },
                            if retryable {
                                "retryable"
                            } else {
                                "authorizing"
                            },
                            failure.retry_not_before_ms.map(|at| at.as_i64()),
                            "ActionAuthorizationDeferred",
                        )
                    }
                }
            };
            tx.execute("UPDATE broker_evaluations SET state=?2,retry_not_before_ms=?3 WHERE evaluation_id=?1",params![request.evaluation.evaluation_id.to_string(),eval_state,backoff]).map_err(StoreError::from_rusqlite)?;
            (
                state,
                event_name,
                json!({"outcome_digest":canonical_sha256(&serde_json::to_value(outcome)?)?,"cause_kind":match cause {BrokerAuthorizationCause::Evaluation=>"evaluation",BrokerAuthorizationCause::HumanApproval {..}=>"human_approval"}}),
            )
        }
        BrokerPhase::Dispatch {
            decision,
            dispatch_id,
            fence,
            ..
        } => {
            if managed_generation.is_none() {
                crate::provider_probes::reject_unqualified_dispatch(tx, action)?;
            }
            let current = current
                .as_ref()
                .ok_or_else(|| invalid("action broker absente"))?;
            require_current_evaluation(tx, current, request.evaluation)?;
            if current.state != ActionState::Authorized
                || *fence != current.fence
                || *fence != intent.lineage_fence
            {
                return Err(invalid("dispatch sans état autorisé/fence exact"));
            }
            validate_live_intent_for_phase(
                tx,
                &daemon,
                now,
                &intent,
                connect_authorized,
                service_launch,
            )?;
            require_policy_unchanged(tx, &intent, request.evaluation)?;
            validate_decision(&intent, request.evaluation, now, decision)?;
            let encoded:String=tx.query_row("SELECT phase_json FROM broker_phase_records WHERE action_id=?1 AND evaluation_id=?2 AND phase_key='authorization'",params![action.to_string(),request.evaluation.evaluation_id.to_string()],|r|r.get(0)).map_err(StoreError::from_rusqlite)?;
            let persisted: Value = serde_json::from_str(&encoded)?;
            verify_authorization_record_matches_decision_tx(tx, &intent, decision, &persisted)?;
            if let Some(service_launch) = service_launch {
                service_launch.validate_dispatch_executor(tx, &intent, decision)?;
            } else if let Some(generation) = managed_generation {
                validate_generation_executor(tx, &intent, decision, generation)?;
            } else {
                validate_executor_profile(tx, &intent, decision)?;
            }
            let broker_request_hash = normalized_dispatch_request_hash(
                &intent,
                request.evaluation,
                decision,
                *dispatch_id,
                *fence,
            )?;
            let request_hash = if let Some(binding) = managed_generation {
                canonical_sha256(&json!({
                    "schema_version":1,
                    "broker_request_digest":broker_request_hash,
                    "managed_generation":binding,
                }))?
            } else {
                broker_request_hash
            };
            crate::recovery_ops::record_action_dispatch_tx(
                tx,
                now,
                &crate::ActionDispatchInput {
                    dispatch_id: dispatch_id.to_string(),
                    action_id: action,
                    ordinal: 1,
                    // L'adaptateur d'une génération de sonde est celui de son transport (REQ-MODEL-015).
                    adapter_id: managed_generation.map_or_else(
                        || {
                            let executor = match decision.executor {
                                BrokerExecutor::Unleash => "unleash",
                                BrokerExecutor::Guard => "guard",
                            };
                            executor.to_owned()
                        },
                        |binding| binding.adapter_id.clone(),
                    ),
                    request_hash,
                    provider_request_id: None,
                    transport_state: "dispatch_committed".to_owned(),
                    receipt_hash: None,
                },
            )?;
            tx.execute("INSERT INTO broker_dispatches (dispatch_id,action_id,evaluation_id,decision_json,authority_generation,daemon_epoch,fence) VALUES (?1,?2,?3,?4,?5,?6,?7)",params![dispatch_id.to_string(),action.to_string(),request.evaluation.evaluation_id.to_string(),serde_json::to_string(decision)?,fence.authority_generation.to_string(),integer(fence.epoch.as_u64())?,integer(fence.fence.as_u64())?]).map_err(StoreError::from_rusqlite)?;
            (
                ActionState::Dispatching,
                "ActionDispatchCommitted",
                json!({"dispatch_id":dispatch_id,"decision_ref":decision.decision_ref,"fence":fence}),
            )
        }
        BrokerPhase::Observation {
            receipt,
            observation_revision,
            cause,
            ..
        } => {
            validate_service_intent(tx, &intent, service_launch)?;
            let current = current
                .as_ref()
                .ok_or_else(|| invalid("action broker absente"))?;
            require_current_evaluation(tx, current, request.evaluation)?;
            if receipt.action_id != action
                || receipt.evaluation_id != request.evaluation.evaluation_id
                || Some(receipt.dispatch_id) != current.dispatch_id
            {
                return Err(invalid("observation non corrélée au dispatch"));
            }
            let (decision,authority,epoch,fence):(String,String,i64,i64)=tx.query_row("SELECT decision_json,authority_generation,daemon_epoch,fence FROM broker_dispatches WHERE dispatch_id=?1 AND action_id=?2 AND evaluation_id=?3",params![receipt.dispatch_id.to_string(),action.to_string(),request.evaluation.evaluation_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(StoreError::from_rusqlite)?;
            let decision: BrokerAuthorizationDecision = serde_json::from_str(&decision)?;
            if receipt.decision_ref != decision.decision_ref
                || authority != current.fence.authority_generation.to_string()
                || epoch != integer(current.fence.epoch.as_u64())?
                || fence != integer(current.fence.fence.as_u64())?
            {
                return Err(invalid("reçu observation/fence divergent"));
            }
            if !matches!(cause, BrokerObservationCause::Execution) {
                return Err(StoreError::EvidenceUnavailable(
                    "preuve d'observation externe/réconciliation non qualifiée".to_owned(),
                ));
            }
            if !matches!(
                current.state,
                ActionState::Dispatching | ActionState::InFlight | ActionState::CancelRequested
            ) || !matches!(
                receipt.state,
                ActionState::ObservedSuccess
                    | ActionState::ObservedFailure
                    | ActionState::OutcomeUnknown
            ) {
                return Err(invalid("transition observation broker refusée"));
            }
            if current.fence.epoch != daemon.daemon_epoch {
                return Err(StoreError::StaleFence {
                    message: "observation exécuteur après redémarrage non qualifiée".to_owned(),
                });
            }
            let max:i64=tx.query_row("SELECT COUNT(*) FROM broker_phase_records WHERE action_id=?1 AND phase_key LIKE 'observation:%'",[action.to_string()],|r|r.get(0)).map_err(StoreError::from_rusqlite)?;
            if integer(observation_revision.as_u64())? != max + 1 {
                return Err(invalid("ordinal observation broker non contigu"));
            }
            let started: i64 = tx
                .query_row(
                    "SELECT started_at_ms FROM action_dispatches WHERE dispatch_id=?1",
                    [receipt.dispatch_id.to_string()],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)?;
            // Une horloge incertaine n'empêche pas de consigner une issue inconnue, ni le refus
            // certain d'un lancement dont aucun processus n'a été démarré.
            let clock_tolerated = config
                .clock_uncertain
                .load(std::sync::atomic::Ordering::Acquire)
                && (((transport_observation.is_some()
                    || service_launch.is_some()
                    || managed_generation_observation.is_some())
                    && receipt.state == ActionState::OutcomeUnknown)
                    || matches!(
                        service_launch_evidence,
                        Some(ServiceLaunchEvidence::Refused(_))
                    ));
            if !clock_tolerated
                && (receipt.observed_at_ms.as_i64() < started
                    || receipt.observed_at_ms.as_i64() > now.as_i64())
            {
                return Err(invalid("horodatage observation broker invalide"));
            }
            transport_completion = match transport_observation {
                Some(TransportObservation::Connect(proof)) => Some(
                    crate::provider_probe_connect_observation::validate_completion(
                        tx, config, &daemon, now, request, proof,
                    )?,
                ),
                Some(TransportObservation::Inventory(proof)) => Some(
                    crate::provider_probe_inventory_observation::validate_completion(
                        tx, config, &daemon, now, request, proof,
                    )?,
                ),
                None => None,
            };
            // Empreinte de la preuve LOCALE complète conservée dans phase_json, aucune attribution fournisseur.
            let local_hash = canonical_sha256(&exact)?;
            crate::backup_requests::validate_backup_observation_tx(tx, &daemon, receipt)?;
            tx.execute("UPDATE action_dispatches SET ended_at_ms=?2,transport_state=?3,receipt_hash=?4 WHERE dispatch_id=?1",params![receipt.dispatch_id.to_string(),receipt.observed_at_ms.as_i64(),receipt.state.to_string(),local_hash.as_prefixed_str()]).map_err(StoreError::from_rusqlite)?;
            (
                receipt.state,
                "ActionObserved",
                json!({"dispatch_id":receipt.dispatch_id,"observation_revision":observation_revision,"state":receipt.state,"output_digest":receipt.output_digest,"cause":cause,"local_observation_digest":local_hash,"proof_provenance":"local_broker_execution_receipt"}),
            )
        }
    };
    tx.execute(
        "UPDATE actions SET state=?2,revision=?3 WHERE action_id=?1",
        params![
            action.to_string(),
            state.to_string(),
            integer(revision.as_u64())?
        ],
    )
    .map_err(StoreError::from_rusqlite)?;
    let payload = json!({"schema_version":1,"action_id":action,"evaluation_id":request.evaluation.evaluation_id,"intent_digest":intent.intent_digest,"state":state,"details":extra});
    let mut payload = payload
        .as_object()
        .cloned()
        .ok_or_else(|| invalid("payload interne broker invalide"))?;
    if let Some(fields) = extra.as_object() {
        payload.extend(fields.clone());
    }
    if let Some(result) = terminal_proof.and_then(|proof| proof.resize_result.as_ref()) {
        payload.insert("terminal_resize".into(), serde_json::to_value(result)?);
    }
    if let Some(binding) = managed_generation {
        payload.insert("managed_generation".into(), serde_json::to_value(binding)?);
    }
    match service_launch_evidence {
        Some(ServiceLaunchEvidence::Attested(proof)) => {
            payload.insert(
                "provider_service_launch".into(),
                serde_json::to_value(proof)?,
            );
        }
        Some(ServiceLaunchEvidence::Refused(record)) => {
            payload.insert(
                "provider_service_launch_refusal".into(),
                serde_json::to_value(record)?,
            );
        }
        None => {}
    }
    // Preuve LOCALE du fait natif d'une génération managée ; jamais une réponse fournisseur.
    if let Some(ManagedGenerationObservationAccess {
        outcome: ManagedGenerationObservationOutcome::Success(native),
        ..
    }) = managed_generation_observation
    {
        payload.insert(
            "managed_generation_observation".into(),
            serde_json::to_value(native)?,
        );
        if let Some(terminal_kind) = native.terminal_kind {
            payload.insert("terminal_kind".into(), serde_json::to_value(terminal_kind)?);
        }
        if let Some(ref reported_model) = native.reported_model {
            payload.insert(
                "reported_model".into(),
                Value::String(reported_model.clone()),
            );
        }
    }
    if state == ActionState::ObservedSuccess
        && let Some(result) =
            crate::terminal_allocations::terminal_release_observation::observed_result(tx, action)?
    {
        payload.insert("terminal_release".into(), serde_json::to_value(result)?);
    }
    let (event_id, sequence) = append_phase_event_tx(
        tx,
        config,
        &daemon,
        now,
        &intent,
        revision,
        event_name,
        &Value::Object(payload),
    )?;
    if matches!(&request.phase, BrokerPhase::Authorizing { .. }) {
        crate::provider_probes::materialize(tx, &intent, &event_id, now)?;
    }
    tx.execute("INSERT INTO broker_phase_records (action_id,evaluation_id,phase_key,phase_json,phase_digest,action_revision,event_id,event_sequence) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",params![action.to_string(),request.evaluation.evaluation_id.to_string(),key,serde_json::to_string(&exact)?,digest.as_prefixed_str(),integer(revision.as_u64())?,event_id,sequence]).map_err(StoreError::from_rusqlite)?;
    if let Some(completion) = transport_completion {
        crate::provider_probe_connect_observation::finish_completion(
            tx,
            config,
            now,
            &completion,
            &event_id,
        )?;
    }
    config.cutpoints.hit(StoreCutpoint::C1BeforeCommandCommit)?;
    Ok(BrokerPhaseCommit {
        action_id: action,
        revision,
        event_cursor: EventCursor::new(
            daemon.stream_id,
            Sequence::new(u64::try_from(sequence).unwrap_or(0)),
        ),
        replayed: false,
    })
}

fn require_current_evaluation(
    tx: &Transaction<'_>,
    current: &BrokerActionSnapshot,
    evaluation: BrokerEvaluation,
) -> Result<(), StoreError> {
    let previous:Option<String>=tx.query_row("SELECT previous_evaluation_id FROM broker_evaluations WHERE evaluation_id=?1 AND action_id=?2",params![evaluation.evaluation_id.to_string(),current.action_id.to_string()],|r|r.get(0)).optional().map_err(StoreError::from_rusqlite)?.ok_or_else(||invalid("évaluation broker absente"))?;
    if current.evaluation_id != evaluation.evaluation_id
        || previous != evaluation.previous_evaluation_id.map(|p| p.to_string())
    {
        return Err(invalid(
            "évaluation broker différente de la chaîne courante",
        ));
    }
    Ok(())
}

fn validate_executor_profile(
    tx: &Transaction<'_>,
    intent: &BrokerIntent,
    decision: &BrokerAuthorizationDecision,
) -> Result<(), StoreError> {
    // Une conversation distante validée par `conversation_turns::broker::validate_intent`
    // (appelé juste avant via `validate_live_intent_for_phase`) a déjà recoupé sa référence
    // secrète opaque unique avec son profil fournisseur (`verify_secret`).
    let remote_conversation_secret_bound = matches!(intent.origin, ActionOrigin::Invocation { .. })
        && intent.manifest.get("verb").and_then(Value::as_str) == Some("model.conversation.remote");
    // Une sonde passive `model.provider.inventory` validée par `provider_probe_connect::validate_bound_destination`
    // (appelé juste avant via `validate_phase_access` avec le jeton `InventoryLive`) a déjà recoupé
    // sa référence secrète opaque unique avec le profil fournisseur authentique (`F-FUNC-04a`).
    let inventory_secret_bound = matches!(intent.origin, ActionOrigin::ControlPlane { .. })
        && intent.manifest.get("verb").and_then(Value::as_str) == Some("model.provider.inventory");
    validate_executor_policy(
        tx,
        intent,
        decision,
        remote_conversation_secret_bound || inventory_secret_bound,
    )
}

/// Profil de l'exécuteur d'un dispatch de génération de sonde, lié au marqueur par son port
/// dédié (REQ-MODEL-015, REQ-SEC-003) : une sonde distante porte la seule référence opaque de
/// son profil, que le port a recoupée avec la préparation et le placement et que le courtier ne
/// résout qu'après autorisation ; une génération managée n'en porte aucune.
fn validate_generation_executor(
    tx: &Transaction<'_>,
    intent: &BrokerIntent,
    decision: &BrokerAuthorizationDecision,
    binding: &crate::provider_probe_generation::dispatch::ManagedGenerationDispatchBinding,
) -> Result<(), StoreError> {
    let remote = binding.adapter_id
        != crate::provider_probe_generation::dispatch::MANAGED_GENERATION_ADAPTER;
    validate_executor_policy(tx, intent, decision, remote)
}

fn validate_executor_policy(
    tx: &Transaction<'_>,
    intent: &BrokerIntent,
    decision: &BrokerAuthorizationDecision,
    secrets_bound_by_marker: bool,
) -> Result<(), StoreError> {
    let policy = read_policy_summary_conn(tx, intent.project_id)?;
    if !decision.applied_obligations.is_empty()
        || decision.executor != BrokerExecutor::Unleash
        || policy.effective_isolation_mode == PolicyIsolationMode::Strict
    {
        return Err(invalid("profil exécuteur/obligations non qualifié"));
    }
    let isolation = intent
        .manifest
        .get("isolation_requirements")
        .ok_or_else(|| invalid("exigences isolation absentes"))?;
    if isolation.get("mode") != Some(&json!("standard"))
        || isolation.get("require_process_confinement") != Some(&json!(false))
        || isolation.get("required_capabilities") != Some(&json!([]))
    {
        return Err(invalid("confinement demandé non qualifié"));
    }
    validate_guard_for_executor_dispatch(intent, &policy, decision)?;
    if !secrets_bound_by_marker && intent.manifest.get("secret_refs") != Some(&json!([])) {
        return Err(invalid(
            "résolution références secrètes non qualifiée pour exécuteur",
        ));
    }
    Ok(())
}

pub(crate) fn validate_execution_dispatch_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    action: ActionId,
    dispatch: unleash_domain::DispatchId,
) -> Result<(), StoreError> {
    let current =
        inspect_action_conn(tx, action)?.ok_or_else(|| invalid("action exécuteur absente"))?;
    if current.state != ActionState::Dispatching
        || current.dispatch_id != Some(dispatch)
        || current.fence.authority_generation != daemon.authority_generation
        || current.fence.epoch != daemon.daemon_epoch
    {
        return Err(invalid("marqueur exécuteur ou lignée non courants"));
    }
    let encoded: String = tx
        .query_row(
            "SELECT intent_json FROM broker_intents WHERE action_id=?1",
            [action.to_string()],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let intent: BrokerIntent =
        serde_json::from_str(&encoded).map_err(|_| invalid("intention exécuteur illisible"))?;
    validate_manifest(&intent)?;
    validate_live_intent(tx, daemon, now, &intent)?;
    let (decision,auth,epoch,fence):(String,String,i64,i64)=tx.query_row("SELECT decision_json,authority_generation,daemon_epoch,fence FROM broker_dispatches WHERE dispatch_id=?1 AND action_id=?2 AND evaluation_id=?3",params![dispatch.to_string(),action.to_string(),current.evaluation_id.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(StoreError::from_rusqlite)?;
    if auth != daemon.authority_generation.to_string()
        || epoch != integer(daemon.daemon_epoch.as_u64())?
        || fence != integer(current.fence.fence.as_u64())?
    {
        return Err(invalid("barrière exécuteur divergente du marqueur"));
    }
    let decision: BrokerAuthorizationDecision =
        serde_json::from_str(&decision).map_err(|_| invalid("décision exécuteur illisible"))?;
    let previous: Option<String> = tx
        .query_row(
            "SELECT previous_evaluation_id FROM broker_evaluations WHERE evaluation_id=?1",
            [current.evaluation_id.to_string()],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    let evaluation = BrokerEvaluation {
        evaluation_id: current.evaluation_id,
        previous_evaluation_id: previous.map(|v| v.parse()).transpose()?,
    };
    require_current_evaluation(tx, &current, evaluation)?;
    require_policy_unchanged(tx, &intent, evaluation)?;
    validate_decision(&intent, evaluation, now, &decision)?;
    validate_executor_profile(tx, &intent, &decision)?;
    let expected =
        normalized_dispatch_request_hash(&intent, evaluation, &decision, dispatch, current.fence)?;
    require_normalized_dispatch_hash(tx, action, dispatch, expected)
}

fn normalized_dispatch_request_hash(
    intent: &BrokerIntent,
    evaluation: BrokerEvaluation,
    decision: &BrokerAuthorizationDecision,
    dispatch: DispatchId,
    fence: LineageFence,
) -> Result<Sha256Digest, StoreError> {
    Ok(canonical_sha256(
        &json!({"schema_version":1,"action_id":intent.action_id,
        "evaluation":evaluation,"intent_digest":intent.intent_digest,"payload_digest":intent.payload_digest,
        "decision":decision,"dispatch_id":dispatch,"fence":fence}),
    )?)
}

fn require_normalized_dispatch_hash(
    tx: &Transaction<'_>,
    action: ActionId,
    dispatch: DispatchId,
    expected: Sha256Digest,
) -> Result<(), StoreError> {
    let valid:i64=tx.query_row("SELECT COUNT(*) FROM action_dispatches WHERE dispatch_id=?1 AND action_id=?2 AND request_hash=?3 AND transport_state='dispatch_committed' AND ended_at_ms IS NULL",params![dispatch.to_string(),action.to_string(),expected.as_prefixed_str()],|r|r.get(0)).map_err(StoreError::from_rusqlite)?;
    if valid != 1 {
        return Err(invalid("requête normalisée du dispatch divergente"));
    }
    Ok(())
}

struct RecordedDispatchRow {
    decision: String,
    evaluation: String,
    previous_evaluation: Option<String>,
    authority: String,
    epoch: i64,
    fence: i64,
}

/// Checks immutable dispatch attribution after I/O, without granting a new effect.
/// Current policy, decision expiry and active subject checks belong before dispatch.
pub(crate) fn validate_recorded_dispatch_binding_tx(
    tx: &Transaction<'_>,
    intent: &BrokerIntent,
    dispatch: DispatchId,
) -> Result<(), StoreError> {
    let recorded=tx.query_row(
        "SELECT d.decision_json,d.evaluation_id,e.previous_evaluation_id,d.authority_generation,d.daemon_epoch,d.fence FROM broker_dispatches d JOIN broker_evaluations e ON e.evaluation_id=d.evaluation_id AND e.action_id=d.action_id WHERE d.dispatch_id=?1 AND d.action_id=?2",
        params![dispatch.to_string(),intent.action_id.to_string()],|row|Ok(RecordedDispatchRow {
            decision:row.get(0)?,evaluation:row.get(1)?,previous_evaluation:row.get(2)?,authority:row.get(3)?,epoch:row.get(4)?,fence:row.get(5)?,
        }),
    )?;
    let evaluation = BrokerEvaluation {
        evaluation_id: recorded.evaluation.parse()?,
        previous_evaluation_id: recorded
            .previous_evaluation
            .map(|id| id.parse())
            .transpose()?,
    };
    let fence = LineageFence::new(
        recorded.authority.parse()?,
        unleash_domain::DaemonEpoch::new(
            u64::try_from(recorded.epoch).map_err(|_| invalid("époque du marqueur négative"))?,
        ),
        Fence::new(
            u64::try_from(recorded.fence).map_err(|_| invalid("fence du marqueur négatif"))?,
        ),
    );
    let decision: BrokerAuthorizationDecision = serde_json::from_str(&recorded.decision)?;
    if fence != intent.lineage_fence
        || decision.action_id != intent.action_id
        || decision.evaluation_id != evaluation.evaluation_id
        || decision.payload_digest != intent.payload_digest
        || decision.scope_revision != intent.scope_revision
        || decision.policy_revision != intent.policy_revision
    {
        return Err(invalid("faisceau du dispatch enregistré divergent"));
    }
    let (encoded,digest):(String,String)=tx.query_row(
        "SELECT phase_json,phase_digest FROM broker_phase_records WHERE action_id=?1 AND evaluation_id=?2 AND phase_key='authorization'",
        params![intent.action_id.to_string(),evaluation.evaluation_id.to_string()],|row|Ok((row.get(0)?,row.get(1)?)),
    )?;
    let authorized: Value = serde_json::from_str(&encoded)?;
    if canonical_sha256(&authorized)?.as_prefixed_str() != digest
        || authorized.get("evaluation") != Some(&serde_json::to_value(evaluation)?)
        || authorized.pointer("/phase/intent_digest")
            != Some(&serde_json::to_value(intent.intent_digest)?)
    {
        return Err(invalid(
            "décision du dispatch différente de l'autorisation durable",
        ));
    }
    verify_authorization_record_matches_decision_tx(tx, intent, &decision, &authorized)?;
    let expected =
        normalized_dispatch_request_hash(intent, evaluation, &decision, dispatch, fence)?;
    require_normalized_dispatch_hash(tx, intent.action_id, dispatch, expected)
}

fn verify_authorization_record_matches_decision_tx(
    tx: &Transaction<'_>,
    intent: &BrokerIntent,
    decision: &BrokerAuthorizationDecision,
    persisted: &Value,
) -> Result<(), StoreError> {
    if persisted.pointer("/phase/outcome/decision") == Some(&serde_json::to_value(decision)?) {
        return Ok(());
    }
    if persisted.pointer("/phase/outcome/outcome") == Some(&json!("approval_required")) {
        let policy = read_policy_summary_conn(tx, intent.project_id)?;
        let requires_guard_phase2 = intent.manifest.get("effects_class")
            != Some(&json!("local_read"))
            && policy
                .guard_config
                .as_ref()
                .is_some_and(|g| g.guard_mode != GuardPolicyMode::BrokerOnly);
        if requires_guard_phase2 {
            return Err(invalid(
                "résolution Phase 2 AI-Guard requise avant dispatch",
            ));
        }
        let Some(persisted_scope) = persisted
            .pointer("/phase/outcome/approval_scope")
            .and_then(Value::as_str)
        else {
            return Err(invalid("décision dispatch différente du résultat durable"));
        };
        let Some(persisted_action) = persisted
            .pointer("/phase/outcome/action_id")
            .and_then(Value::as_str)
        else {
            return Err(invalid("décision dispatch différente du résultat durable"));
        };
        if persisted_action != intent.action_id.to_string()
            || decision.action_id != intent.action_id
            || decision.payload_digest != intent.payload_digest
            || decision.scope_revision != intent.scope_revision
            || decision.policy_revision != intent.policy_revision
            || !decision.applied_obligations.is_empty()
            || decision.fallback_policy_ref.is_some()
            || decision.executor != BrokerExecutor::Unleash
            || decision.from_cache
            || decision.source_evaluation_id.is_some()
            || decision.expiry.is_some()
        {
            return Err(invalid("décision dispatch différente du résultat durable"));
        }
        let approved: Option<(String, String, String, Option<String>)> = tx
            .query_row(
                "SELECT r.resolution_id, r.approval_scope, r.payload_digest, a.authorization_ref
                 FROM approval_resolutions r
                 JOIN actions a ON a.action_id = r.action_id
                 JOIN command_receipts c ON c.receipt_id = r.command_receipt_id
                 WHERE r.action_id = ?1
                   AND r.decision = 'approve'
                   AND c.command_type = 'ResolveActionApproval'
                   AND c.state = 'completed'
                 ORDER BY r.action_revision_after DESC LIMIT 1",
                [intent.action_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(StoreError::from_rusqlite)?;
        if let Some((resolution_id, approval_scope, payload_digest, auth_ref)) = approved
            && approval_scope == persisted_scope
            && payload_digest == intent.payload_digest.as_prefixed_str()
            && auth_ref.as_deref() == Some(resolution_id.as_str())
            && decision.decision_ref == format!("approval:{resolution_id}")
        {
            return Ok(());
        }
    }
    Err(invalid("décision dispatch différente du résultat durable"))
}

const PREAUTHORIZED_FALLBACK_REF: &str = "policy.local.fallback.v1";

pub(crate) fn validate_external_guard_config_qualified(
    guard: &crate::GuardConfigRecord,
) -> Result<(), StoreError> {
    if guard.guard_mode == GuardPolicyMode::BrokerOnly {
        return Ok(());
    }
    let supported_profile = matches!(
        guard.guard_mapping_profile.as_str(),
        "none_accepted"
            | "unleash.guard_mapping.none_accepted.v1"
            | "unleash.guard_mapping.approval_v1"
    );
    let supported_transport = matches!(
        guard.transport,
        GuardTransport::HttpsTls | GuardTransport::HttpsMtls
    );
    if !supported_transport
        || guard
            .endpoint
            .as_deref()
            .is_none_or(|ep| ep.trim().is_empty())
        || !supported_profile
    {
        return Err(invalid("évaluation Guard externe non qualifiée"));
    }
    match guard.guard_mode {
        GuardPolicyMode::BrokerOnly => Ok(()),
        GuardPolicyMode::GuardRequired => {
            if guard.fallback_policy_ref.is_some() {
                return Err(invalid(
                    "fallback_policy_ref interdit en mode guard_required",
                ));
            }
            Ok(())
        }
        GuardPolicyMode::GuardOptional => {
            if guard.fallback_policy_ref.as_deref() != Some(PREAUTHORIZED_FALLBACK_REF) {
                return Err(invalid("politique de repli Guard non préautorisée"));
            }
            Ok(())
        }
    }
}

pub(crate) fn validate_guard_for_executor_dispatch(
    intent: &BrokerIntent,
    policy: &crate::PolicySummary,
    decision: &BrokerAuthorizationDecision,
) -> Result<(), StoreError> {
    let Some(guard) = policy.guard_config.as_ref() else {
        if decision.fallback_policy_ref.is_some() {
            return Err(invalid("repli Guard interdit sans mode guard_optional"));
        }
        return Ok(());
    };
    if intent.manifest.get("effects_class") == Some(&json!("local_read"))
        || guard.guard_mode == GuardPolicyMode::BrokerOnly
    {
        if decision.fallback_policy_ref.is_some() {
            return Err(invalid(
                "repli Guard interdit en mode broker_only/local_read",
            ));
        }
        return Ok(());
    }
    validate_external_guard_config_qualified(guard)?;
    match guard.guard_mode {
        GuardPolicyMode::BrokerOnly => Ok(()),
        GuardPolicyMode::GuardRequired => {
            if decision.fallback_policy_ref.is_some() {
                return Err(invalid("repli Guard interdit en mode guard_required"));
            }
            Ok(())
        }
        GuardPolicyMode::GuardOptional => {
            if let Some(ref fb) = decision.fallback_policy_ref
                && (fb != PREAUTHORIZED_FALLBACK_REF
                    || guard.fallback_policy_ref.as_deref() != Some(fb.as_str()))
            {
                return Err(invalid("politique de repli Guard non préautorisée"));
            }
            Ok(())
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Contexte explicite de l’événement interne atomique, sans commande fictive"
)]
pub(crate) fn append_phase_event_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    intent: &BrokerIntent,
    revision: Revision,
    event_name: &str,
    payload: &Value,
) -> Result<(String, i64), StoreError> {
    let event = config.id_generator.new_uuid().to_string();
    tx.execute("INSERT INTO events (event_id,stream_id,aggregate_type,aggregate_id,aggregate_revision,event_ordinal,event_type,schema_version,project_id,actor_ref,actor_id,occurred_at_ms,recorded_at_ms,payload_json,payload_state,payload_hash,sensitivity,command_actor_id,command_id,causation_kind,causation_id,causation_receipt_id,correlation_id) VALUES (?1,?2,'action',?3,?4,(SELECT COALESCE(MAX(event_ordinal)+1,0) FROM events WHERE aggregate_type='action' AND aggregate_id=?3 AND aggregate_revision=?4),?5,1,?6,?7,?7,?8,?8,?9,'full',?10,'restricted',NULL,NULL,'action',?3,NULL,?3)",params![event,daemon.stream_id.to_string(),intent.action_id.to_string(),integer(revision.as_u64())?,event_name,intent.project_id.map(|p|p.to_string()),intent.principal_id.as_str(),now.as_i64(),serde_json::to_string(payload)?,canonical_sha256(payload)?.as_prefixed_str()]).map_err(StoreError::from_rusqlite)?;
    let sequence = tx.last_insert_rowid();
    tx.execute("INSERT INTO outbox (event_id,destination,state,delivery_attempt,next_attempt_at_ms,authority_generation,consumer_version,delivery_key,rearm_count) VALUES (?1,'clients','pending',0,?2,?3,?4,?5,0)",params![event,now.as_i64(),daemon.authority_generation.to_string(),config.consumer_version,format!("{event}:clients")]).map_err(StoreError::from_rusqlite)?;
    Ok((event, sequence))
}

impl BrokerPhaseStore for crate::UnleashStore {
    fn commit_broker_phase(
        &self,
        request: BrokerPhaseRequest,
    ) -> Result<BrokerPhaseCommit, StoreError> {
        Self::commit_broker_phase(self, request)
    }
    fn inspect_broker_action(
        &self,
        action_id: ActionId,
    ) -> Result<Option<BrokerActionSnapshot>, StoreError> {
        Self::inspect_broker_action(self, action_id)
    }
}
