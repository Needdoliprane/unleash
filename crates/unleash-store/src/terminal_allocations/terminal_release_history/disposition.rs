// SPDX-License-Identifier: Apache-2.0
//! Store-only factual disposition of a sealed historical terminal release.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};
use unleash_domain::{
    ActionId, ActionState, ActorId, CommandId, DaemonMode, DispatchId, Fence, ProcessRunUuid,
    ProjectId, ReceiptId, Revision, RunId, Sha256Digest, TerminalId, TimestampMs,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, LineageStatus, ReceiptState, ReconcileProcessPayload,
    TERMINAL_RELEASE_DISPOSITION_EVENT, TERMINAL_RELEASE_DISPOSITION_RESULT_PREFIX,
    TerminalReleaseDispositionRecordedPayload, canonical_sha256,
    terminal_release_disposition_result_ref,
};

use super::super::terminal_control_history::{
    HistoricalTransferHeader, MAX_PROOF_BYTES, validate_historical_dispatch,
};
use super::super::terminal_release::{guard_other_pending, read_conn_release};
use super::super::terminal_release_observation::validate_native;
use super::super::terminal_release_types::{
    TerminalReleaseContext, TerminalReleaseObservation, TerminalReleaseRecord, TerminalReleaseState,
};
use super::super::{
    TerminalAllocationRecord, TerminalAllocationScope, control_identity, control_lease, integer,
    invalid, key, pool_bindings, read_conn, stale,
};
use super::route::verify_receipt_link;
use super::seal::{TerminalReleaseHistoryFact, inspect_sealed};
use super::{
    TerminalReleaseHistorySource, TerminalReleaseHistoryTarget, hidden, validate_intent,
    validate_receipt,
};
use crate::commands::read_command_receipt_inspection;
use crate::objects::read_verified_evidence_bytes_bounded;
use crate::policies_secrets::{SubjectKind, ensure_subject_not_blocked_tx, require_reconciler};
use crate::{
    AggregateKind, BrokerActionSnapshot, BrokerIntent, CallerAuthority, CallerRole,
    CommitCommandRequest, DaemonStateRow, ReceiptInspectionOutcome, StoreConfig, StoreError,
};

/// Prefix reserved for references emitted by `dispose_terminal_release`.
pub const TERMINAL_RELEASE_DISPOSITION_PREFIX: &str = TERMINAL_RELEASE_DISPOSITION_RESULT_PREFIX;

#[derive(Debug, Clone)]
pub(crate) struct DispositionTarget {
    pub(crate) project_id: ProjectId,
    pub(crate) terminal_id: TerminalId,
    pub(crate) process_run_uuid: ProcessRunUuid,
    pub(crate) source_action_id: ActionId,
    pub(crate) source_dispatch_id: DispatchId,
    pub(crate) source_receipt_id: ReceiptId,
    pub(crate) history_command_id: CommandId,
    pub(crate) history_receipt_id: ReceiptId,
    pub(crate) history_result_ref: String,
    pub(crate) observation_object_hash: Sha256Digest,
}

impl DispositionTarget {
    pub(crate) const fn history_target(&self) -> TerminalReleaseHistoryTarget {
        TerminalReleaseHistoryTarget {
            project_id: self.project_id,
            terminal_id: self.terminal_id,
            process_run_uuid: self.process_run_uuid,
            action_id: self.source_action_id,
            dispatch_id: self.source_dispatch_id,
        }
    }
}

pub(crate) struct DispositionCommand<'a> {
    pub(crate) caller: &'a CallerAuthority,
    pub(crate) envelope: &'a CommandEnvelope,
    pub(crate) receipt_id: ReceiptId,
}

struct VerifiedSource {
    record: TerminalReleaseRecord,
    source: TerminalReleaseHistorySource,
    broker: BrokerActionSnapshot,
}

fn contract(message: &'static str) -> StoreError {
    StoreError::ContractViolation {
        reason: None,
        message: message.to_owned(),
    }
}

pub(crate) fn result_ref(target: &DispositionTarget) -> String {
    terminal_release_disposition_result_ref(target.source_action_id, target.source_dispatch_id)
}

pub(crate) fn decode_shape(
    caller: &CallerAuthority,
    envelope: &CommandEnvelope,
) -> Result<DispositionTarget, StoreError> {
    let payload: ReconcileProcessPayload =
        serde_json::from_value(Value::Object(envelope.payload.clone()))
            .map_err(|_| invalid("terminal release disposition payload is invalid"))?;
    payload
        .validate()
        .map_err(|_| invalid("terminal release disposition payload failed validation"))?;
    let ReconcileProcessPayload::DisposeTerminalRelease {
        terminal_id,
        process_run_uuid,
        source_action_id,
        source_dispatch_id,
        source_receipt_id,
        history_command_id,
        history_receipt_id,
        history_result_ref,
        observation_object_hash,
    } = payload
    else {
        return Err(invalid("expected dispose_terminal_release payload"));
    };
    let project_id = envelope
        .project_id
        .ok_or_else(|| invalid("terminal release disposition requires its exact project"))?;
    if envelope.command_type != "ReconcileProcess"
        || project_id.as_uuid().is_nil()
        || terminal_id.as_uuid() != envelope.aggregate_id
        || envelope
            .actor_ref
            .as_deref()
            .is_some_and(|actor| actor != caller.actor_id.as_str())
    {
        return Err(invalid(
            "terminal release disposition command identity is invalid",
        ));
    }
    Ok(DispositionTarget {
        project_id,
        terminal_id,
        process_run_uuid,
        source_action_id,
        source_dispatch_id,
        source_receipt_id,
        history_command_id,
        history_receipt_id,
        history_result_ref,
        observation_object_hash,
    })
}

pub(crate) fn validate_command(
    req: &CommitCommandRequest,
    caller: &CallerAuthority,
) -> Result<(), StoreError> {
    let target = decode_shape(caller, &req.envelope)?;
    require_reconciler(caller, "ReconcileProcess")?;
    if caller.actor_id != req.actor_id
        || req.target_aggregate != AggregateKind::TerminalControl
        || req.receipt_state != ReceiptState::Completed
        || req.result_ref.as_deref() != Some(result_ref(&target).as_str())
        || req.operation_id.is_some()
        || req.retention_days_override.is_some()
        || req.fence_assertion.is_some()
        || !req.events.is_empty()
        || !req.capacity_reservations.is_empty()
        || !req.budget_reservations.is_empty()
    {
        return Err(invalid(
            "terminal release disposition command carries unexpected effects",
        ));
    }
    Ok(())
}

pub(crate) fn commit_tx(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    command: &DispositionCommand<'_>,
) -> Result<Revision, StoreError> {
    let target = decode_shape(command.caller, command.envelope)?;
    let active_principal = check_mode_and_authority(tx, daemon, command.caller, target.project_id)?;
    let verified = load_and_verify_source(
        tx,
        daemon,
        command.caller,
        &active_principal,
        command.envelope,
        &target,
    )?;
    let fact = verify_sealed_attestation(tx, config, daemon, command.caller, &verified, &target)?;
    apply_disposition(tx, config, daemon, now, command, &verified, &fact, &target)
}

fn check_mode_and_authority(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    caller: &CallerAuthority,
    project_id: ProjectId,
) -> Result<ActorId, StoreError> {
    require_reconciler(caller, "ReconcileProcess")?;
    match daemon.mode {
        DaemonMode::Ready | DaemonMode::Degraded => {}
        DaemonMode::Recovering if caller.role == CallerRole::ReconcileCoordinator => {}
        _ => {
            return Err(StoreError::RecoveryInProgress(
                "daemon mode forbids terminal release disposition".into(),
            ));
        }
    }
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT principal_id, state FROM principals
             WHERE actor_id = ?1 AND principal_kind = 'user'",
            [caller.actor_id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((principal_id, state)) = row else {
        return Err(hidden());
    };
    if state != "active" {
        return Err(StoreError::Unauthorized(
            "caller principal is not active".into(),
        ));
    }
    let active_principal = ActorId::new(principal_id)?;
    for id in [active_principal.as_str(), caller.actor_id.as_str()] {
        ensure_subject_not_blocked_tx(tx, SubjectKind::Actor, id, Some(project_id))?;
    }
    Ok(active_principal)
}

fn load_and_verify_source(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    caller: &CallerAuthority,
    active_principal: &ActorId,
    envelope: &CommandEnvelope,
    target: &DispositionTarget,
) -> Result<VerifiedSource, StoreError> {
    let record = load_visible_release(tx, caller, active_principal, target)?;
    let c = &record.context;
    check_control_revision(tx, c, envelope)?;
    guard_other_pending(tx, target.terminal_id)?;
    if c.schema_version != 1 || c.resource_fence == Fence::new(0) {
        return Err(contract("source release schema or fence is invalid"));
    }
    if c.authority_generation != daemon.authority_generation {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: daemon.authority_generation,
            actual: c.authority_generation,
            command_id: Some(envelope.command_id),
        });
    }
    if c.daemon_epoch > daemon.daemon_epoch || c.daemon_boot_identity != daemon.boot_identity {
        return Err(stale("source release epoch or boot differs from daemon"));
    }
    check_source_receipt_id(tx, caller, c, target.source_receipt_id)?;
    let broker = crate::broker_writer::inspect_action_conn(tx, target.source_action_id)?
        .ok_or_else(hidden)?;
    if !matches!(
        record.state,
        TerminalReleaseState::RetireResolved | TerminalReleaseState::OutcomeUnknown
    ) || broker.state != ActionState::OutcomeUnknown
        || record.dispatch_id != Some(target.source_dispatch_id)
        || broker.dispatch_id != Some(target.source_dispatch_id)
    {
        return Err(contract(
            "source terminal release is not an eligible outcome_unknown dispatch",
        ));
    }
    map_receipt_err(validate_receipt(tx, c))?;
    let allocation = validate_registration_and_holds(tx, daemon, c)?;
    validate_live_lease_and_fence(tx, c, &allocation)?;
    let encoded: String = tx
        .query_row(
            "SELECT intent_json FROM broker_intents WHERE action_id = ?1",
            [target.source_action_id.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| contract("source release broker intent is missing"))?;
    let intent: BrokerIntent = serde_json::from_str(&encoded)?;
    map_contract_err(validate_intent(&record, &broker, &intent))?;
    let (evaluation, dispatched_at_ms) = map_contract_err(validate_historical_dispatch(
        tx,
        &broker,
        &intent,
        target.source_dispatch_id,
    ))?;
    let source = TerminalReleaseHistorySource {
        context: record.context.clone(),
        key: super::super::terminal_release_types::TerminalReleaseNativeKey {
            header: HistoricalTransferHeader {
                protocol_version: unleash_protocol::HOST_PROTOCOL_VERSION,
                process_run_uuid: c.process_run_uuid,
                authority_generation: c.authority_generation,
                daemon_epoch: c.daemon_epoch,
                resource_fence: c.resource_fence,
                command_id: c.command_id,
                action_id: c.action_id,
                payload_hash: record.context_digest,
            },
            dispatch_id: target.source_dispatch_id,
            initial_context_digest: c.initial_context_digest,
            lease_id: c.lease_id,
            control_revision: c.control_revision,
        },
        evaluation_id: evaluation.evaluation_id,
        intent_digest: intent.intent_digest,
        dispatched_at_ms,
        action_revision: broker.revision,
    };
    Ok(VerifiedSource {
        record,
        source,
        broker,
    })
}

fn load_visible_release(
    tx: &Transaction<'_>,
    caller: &CallerAuthority,
    active_principal: &ActorId,
    target: &DispositionTarget,
) -> Result<TerminalReleaseRecord, StoreError> {
    let visible: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM terminal_release_intents
         WHERE action_id = ?1 AND actor_id = ?2 AND principal_id = ?3 AND terminal_id = ?4
           AND json_extract(context_json, '$.project_id') = ?5
           AND json_extract(context_json, '$.process_run_uuid') = ?6)",
        params![
            target.source_action_id.to_string(),
            caller.actor_id.as_str(),
            active_principal.as_str(),
            target.terminal_id.to_string(),
            target.project_id.to_string(),
            target.process_run_uuid.to_string()
        ],
        |row| row.get(0),
    )?;
    if !visible {
        return Err(hidden());
    }
    let record = read_conn_release(tx, target.source_action_id)?.ok_or_else(hidden)?;
    let c = &record.context;
    if c.actor_id != caller.actor_id
        || c.principal_id != *active_principal
        || c.project_id != target.project_id
        || c.terminal_id != target.terminal_id
        || c.process_run_uuid != target.process_run_uuid
    {
        return Err(hidden());
    }
    let owns_mission: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM missions m JOIN projects p ON p.project_id = m.project_id
         WHERE m.mission_id = ?1 AND m.project_id = ?2
           AND m.owner_kind = 'user' AND m.owner_user_id = ?3)",
        params![
            c.mission_id.to_string(),
            c.project_id.to_string(),
            active_principal.as_str()
        ],
        |row| row.get(0),
    )?;
    if !owns_mission {
        return Err(hidden());
    }
    Ok(record)
}

fn check_control_revision(
    tx: &Transaction<'_>,
    c: &TerminalReleaseContext,
    envelope: &CommandEnvelope,
) -> Result<(), StoreError> {
    let current_rev_i64: Option<i64> = tx
        .query_row(
            "SELECT control_revision FROM terminal_sessions WHERE terminal_id = ?1",
            [c.terminal_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(current_rev_i64) = current_rev_i64 else {
        return Err(hidden());
    };
    let current_revision = Revision::new(
        u64::try_from(current_rev_i64)
            .map_err(|_| contract("terminal control revision invalid"))?,
    );
    if envelope.expected_revision != current_revision {
        return Err(StoreError::RevisionConflict {
            current_revision,
            expected_revision: envelope.expected_revision,
            command_id: Some(envelope.command_id),
        });
    }
    if current_revision != c.control_revision {
        return Err(stale(
            "terminal control revision advanced beyond source release",
        ));
    }
    Ok(())
}

fn check_source_receipt_id(
    tx: &Transaction<'_>,
    caller: &CallerAuthority,
    c: &TerminalReleaseContext,
    provided: ReceiptId,
) -> Result<(), StoreError> {
    if provided == c.receipt_id {
        return Ok(());
    }
    let known: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM command_receipts WHERE receipt_id = ?1 AND actor_id = ?2)",
        params![provided.to_string(), caller.actor_id.as_str()],
        |row| row.get(0),
    )?;
    if !known {
        return Err(hidden());
    }
    Err(contract(
        "source_receipt_id differs from the release acceptance receipt",
    ))
}

fn validate_registration_and_holds(
    tx: &Transaction<'_>,
    daemon: &DaemonStateRow,
    c: &TerminalReleaseContext,
) -> Result<TerminalAllocationRecord, StoreError> {
    let allocation = read_conn(tx, c.terminal_id)?
        .ok_or_else(|| contract("source release launch allocation is missing"))?;
    let initial = &allocation.context;
    if initial.process_run_uuid != c.process_run_uuid
        || initial.daemon_boot_identity != c.daemon_boot_identity
    {
        return Err(stale("source terminal physical generation was replaced"));
    }
    if allocation.context_digest != c.initial_context_digest
        || initial.action_id != c.initial_action_id
        || initial.host_id != c.host_id
        || initial.process_id != c.process_id
        || initial.actor_id != c.actor_id
        || initial.principal_id != c.principal_id
        || initial.authority_generation != c.authority_generation
        || initial.preparation.mission_id != c.mission_id
        || !matches!(
            initial.preparation.scope,
            TerminalAllocationScope::ProjectConfiguration { project_id, .. }
                if project_id == c.project_id
        )
        || control_identity(tx, daemon, &allocation)
            .map_err(|_| contract("source release OS identity differs from ledger"))?
            != c.expected_os_identity
    {
        return Err(contract("source release registration differs from ledger"));
    }
    for ((pool, kind), id) in pool_bindings(&initial.preparation.auxiliary)
        .into_iter()
        .zip([
            initial.host_reservation_id,
            initial.child_reservation_id,
            initial.pty_reservation_id,
        ])
    {
        let (owner_type, owner) = if kind == "pty" {
            ("terminal", initial.terminal_id.to_string())
        } else {
            ("process", initial.process_id.to_string())
        };
        let held: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM capacity_reservations
             WHERE reservation_id = ?1 AND pool_id = ?2 AND owner_type = ?3 AND owner_id = ?4
               AND amount = 1 AND admission_class IS NULL
               AND state IN ('held', 'reconciling') AND authority_generation = ?5
               AND daemon_epoch BETWEEN ?6 AND ?7)",
            params![
                id.to_string(),
                pool.to_string(),
                owner_type,
                owner,
                daemon.authority_generation.to_string(),
                integer(initial.daemon_epoch.as_u64())?,
                integer(daemon.daemon_epoch.as_u64())?
            ],
            |row| row.get(0),
        )?;
        if !held {
            return Err(contract(
                "source release must retain its three physical reservations",
            ));
        }
    }
    Ok(allocation)
}

fn validate_live_lease_and_fence(
    tx: &Transaction<'_>,
    c: &TerminalReleaseContext,
    allocation: &TerminalAllocationRecord,
) -> Result<(), StoreError> {
    let resource_key = key(&allocation.context.preparation)?;
    let lease = control_lease(tx, c.lease_id)?;
    if lease.authority_generation != c.authority_generation
        || lease.daemon_epoch != c.daemon_epoch
        || lease.boot_identity != c.daemon_boot_identity
        || lease.resource_kind != "terminal"
        || lease.resource_key != resource_key
        || lease.owner_type != "principal"
        || lease.owner_id != c.principal_id.as_str()
        || lease.fence != c.resource_fence
    {
        return Err(contract("source lease coordinates differ from release"));
    }
    if !matches!(lease.state.as_str(), "reconciling" | "suspect") {
        return Err(stale(
            "source release lease is not eligible for disposition",
        ));
    }
    let session_ok: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM terminal_sessions s
         JOIN processes p ON p.process_id = s.process_id
         JOIN resource_leases l ON l.lease_id = s.lease_id
         JOIN resource_fences f ON f.authority_generation = l.authority_generation
           AND f.resource_kind = l.resource_kind AND f.resource_key = l.resource_key
         WHERE s.terminal_id = ?1 AND s.process_id = ?2 AND s.lease_id = ?3
           AND s.control_revision = ?4 AND s.state IN ('ready', 'busy', 'detached', 'suspect')
           AND p.state IN ('live', 'suspect') AND l.expires_at_ms = ?5 AND f.last_fence = ?6)",
        params![
            c.terminal_id.to_string(),
            c.process_id.to_string(),
            c.lease_id.to_string(),
            integer(c.control_revision.as_u64())?,
            c.source_expires_at_ms.as_i64(),
            integer(c.resource_fence.as_u64())?
        ],
        |row| row.get(0),
    )?;
    if !session_ok {
        return Err(stale(
            "source lease, fence or controller pointer was superseded",
        ));
    }
    Ok(())
}

fn verify_sealed_attestation(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    caller: &CallerAuthority,
    verified: &VerifiedSource,
    target: &DispositionTarget,
) -> Result<TerminalReleaseHistoryFact, StoreError> {
    let history_receipt = load_history_receipt(tx, caller, &verified.source.context, target)?;
    let fact = inspect_sealed(tx, config, daemon, &verified.source)?.ok_or_else(|| {
        StoreError::EvidenceUnavailable("sealed historical release attestation is missing".into())
    })?;
    if fact.observation_object_hash != target.observation_object_hash
        || fact.source_receipt_id != target.source_receipt_id
    {
        return Err(contract(
            "disposition observation_object_hash differs from sealed attestation",
        ));
    }
    verify_receipt_link(tx, caller, target.history_target(), &history_receipt, &fact)?;
    Ok(fact)
}

fn load_history_receipt(
    tx: &Transaction<'_>,
    caller: &CallerAuthority,
    c: &TerminalReleaseContext,
    target: &DispositionTarget,
) -> Result<CommandReceipt, StoreError> {
    let ReceiptInspectionOutcome::Full(inspected) =
        read_command_receipt_inspection(tx, &caller.actor_id, target.history_command_id)?
    else {
        return Err(StoreError::EvidenceUnavailable(
            "historical release attestation receipt was purged".into(),
        ));
    };
    let receipt = inspected.receipt;
    if receipt.receipt_id != target.history_receipt_id {
        let known: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM command_receipts WHERE receipt_id = ?1 AND actor_id = ?2)",
            params![
                target.history_receipt_id.to_string(),
                caller.actor_id.as_str()
            ],
            |row| row.get(0),
        )?;
        if !known {
            return Err(hidden());
        }
        return Err(contract(
            "history_receipt_id does not match history_command_id",
        ));
    }
    let exact_type: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM command_receipts
         WHERE actor_id = ?1 AND command_id = ?2 AND receipt_id = ?3
           AND command_type = 'ReconcileProcess' AND state = 'completed')",
        params![
            caller.actor_id.as_str(),
            target.history_command_id.to_string(),
            receipt.receipt_id.to_string()
        ],
        |row| row.get(0),
    )?;
    if !exact_type
        || inspected.lineage_status != LineageStatus::Current
        || receipt.state != ReceiptState::Completed
        || receipt.aggregate_id != target.terminal_id.as_uuid()
        || receipt.new_revision != c.control_revision
        || receipt.result_ref.as_deref() != Some(target.history_result_ref.as_str())
    {
        return Err(contract(
            "historical attestation receipt contradicts disposition coordinates",
        ));
    }
    Ok(receipt)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Single atomic ledger disposition transition across action, terminal, lease and run"
)]
fn apply_disposition(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    command: &DispositionCommand<'_>,
    verified: &VerifiedSource,
    fact: &TerminalReleaseHistoryFact,
    target: &DispositionTarget,
) -> Result<Revision, StoreError> {
    let c = &verified.source.context;
    let next_action_rev = verified
        .broker
        .revision
        .as_u64()
        .checked_add(1)
        .ok_or_else(|| contract("action revision exhausted"))?;
    let next_control_rev = c
        .control_revision
        .as_u64()
        .checked_add(1)
        .ok_or_else(|| contract("terminal control revision exhausted"))?;
    let run_id_opt: Option<String> = tx.query_row(
        "SELECT run_id FROM actions WHERE action_id = ?1",
        [c.action_id.to_string()],
        |row| row.get(0),
    )?;
    let run_id = run_id_opt.as_deref().map(str::parse::<RunId>).transpose()?;

    let updated_action = tx.execute(
        "UPDATE actions
         SET state = 'observed_success',
             reconciliation_status = 'effect_observed',
             revision = ?1,
             updated_at_ms = ?2
         WHERE action_id = ?3 AND state = 'outcome_unknown' AND revision = ?4",
        params![
            integer(next_action_rev)?,
            now.as_i64(),
            c.action_id.to_string(),
            integer(verified.broker.revision.as_u64())?
        ],
    )?;
    if updated_action != 1 {
        return Err(contract("source release action CAS lost"));
    }

    let (reconciled_event_id, terminal_event_id) = append_disposition_events(
        tx,
        config,
        daemon,
        now,
        command,
        c,
        fact,
        target,
        next_action_rev,
        next_control_rev,
    )?;

    update_control_and_intent(
        tx,
        c,
        &verified.record,
        fact,
        target.source_dispatch_id,
        &terminal_event_id,
    )?;

    if let Some(run_id) = run_id {
        resolve_linked_blocked_run(
            tx,
            config,
            daemon,
            now,
            command,
            c,
            &reconciled_event_id,
            run_id,
        )?;
    }

    Ok(Revision::new(next_control_rev))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Insert causally linked ActionReconciled and TerminalReleaseDispositionRecorded events"
)]
fn append_disposition_events(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    command: &DispositionCommand<'_>,
    c: &TerminalReleaseContext,
    fact: &TerminalReleaseHistoryFact,
    target: &DispositionTarget,
    next_action_rev: u64,
    next_control_rev: u64,
) -> Result<(String, String), StoreError> {
    let action_payload = json!({
        "outcome": "confirmed_success",
        "new_state": "observed_success",
        "reason": "terminal_release_disposition",
        "source_dispatch_id": target.source_dispatch_id,
        "source_receipt_id": c.receipt_id,
        "history_receipt_id": target.history_receipt_id,
        "evidence_digest": fact.observation_object_hash
    });
    let reconciled_event_id = insert_disposition_event(
        tx,
        config,
        daemon,
        now,
        &DispositionEventSpec {
            aggregate_type: AggregateKind::Action,
            aggregate_id: c.action_id.as_uuid(),
            aggregate_revision: Revision::new(next_action_rev),
            event_type: "ActionReconciled",
            project_id: c.project_id,
            actor_id: &command.caller.actor_id,
            command_id: command.envelope.command_id,
            causation: DispositionCausation::Command(command.receipt_id),
            correlation_id: c.terminal_id.as_uuid(),
            payload: &action_payload,
            outbox: &["clients"],
        },
    )?;
    let terminal_payload = TerminalReleaseDispositionRecordedPayload {
        source_action_id: c.action_id,
        source_dispatch_id: target.source_dispatch_id,
        source_receipt_id: c.receipt_id,
        history_receipt_id: target.history_receipt_id,
        observation_object_hash: fact.observation_object_hash,
    };
    let terminal_event_id = insert_disposition_event(
        tx,
        config,
        daemon,
        now,
        &DispositionEventSpec {
            aggregate_type: AggregateKind::TerminalControl,
            aggregate_id: c.terminal_id.as_uuid(),
            aggregate_revision: Revision::new(next_control_rev),
            event_type: TERMINAL_RELEASE_DISPOSITION_EVENT,
            project_id: c.project_id,
            actor_id: &command.caller.actor_id,
            command_id: command.envelope.command_id,
            causation: DispositionCausation::Event(&reconciled_event_id),
            correlation_id: c.terminal_id.as_uuid(),
            payload: &terminal_payload,
            outbox: &["clients", "harness"],
        },
    )?;
    Ok((reconciled_event_id, terminal_event_id))
}

fn update_control_and_intent(
    tx: &Transaction<'_>,
    c: &TerminalReleaseContext,
    record: &TerminalReleaseRecord,
    fact: &TerminalReleaseHistoryFact,
    source_dispatch_id: DispatchId,
    terminal_event_id: &str,
) -> Result<(), StoreError> {
    let updated_lease = tx.execute(
        "UPDATE resource_leases
         SET state = 'released'
         WHERE lease_id = ?1 AND state IN ('reconciling', 'suspect')
           AND authority_generation = ?2 AND daemon_epoch = ?3
           AND fence = ?4 AND expires_at_ms = ?5",
        params![
            c.lease_id.to_string(),
            c.authority_generation.to_string(),
            integer(c.daemon_epoch.as_u64())?,
            integer(c.resource_fence.as_u64())?,
            c.source_expires_at_ms.as_i64()
        ],
    )?;
    if updated_lease != 1 {
        return Err(stale("source release lease CAS lost"));
    }
    let updated_session = tx.execute(
        "UPDATE terminal_sessions
         SET control_revision = control_revision + 1
         WHERE terminal_id = ?1 AND process_id = ?2 AND lease_id = ?3
           AND control_revision = ?4
           AND state IN ('ready', 'busy', 'detached', 'suspect')",
        params![
            c.terminal_id.to_string(),
            c.process_id.to_string(),
            c.lease_id.to_string(),
            integer(c.control_revision.as_u64())?
        ],
    )?;
    if updated_session != 1 {
        return Err(stale("source terminal control revision CAS lost"));
    }
    let updated_intent = tx.execute(
        "UPDATE terminal_release_intents
         SET state = 'disposed',
             revision = revision + 1,
             observation_object_hash = ?2,
             disposition_event_id = ?3
         WHERE action_id = ?1 AND state IN ('retire_resolved', 'outcome_unknown') AND revision = ?4
           AND dispatch_id = ?5 AND observation_object_hash IS NULL
           AND disposition_event_id IS NULL",
        params![
            c.action_id.to_string(),
            fact.observation_object_hash.as_prefixed_str(),
            terminal_event_id,
            integer(record.revision.as_u64())?,
            source_dispatch_id.to_string()
        ],
    )?;
    if updated_intent != 1 {
        return Err(contract("source release disposition intent CAS lost"));
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Run barrier re-evaluation tied to the ActionReconciled causation event"
)]
fn resolve_linked_blocked_run(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    command: &DispositionCommand<'_>,
    c: &TerminalReleaseContext,
    reconciled_event_id: &str,
    run_id: RunId,
) -> Result<(), StoreError> {
    let run_row: Option<(String, i64)> = tx
        .query_row(
            "SELECT state, revision FROM workflow_runs WHERE run_id = ?1",
            [run_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((run_state, run_rev)) = run_row else {
        return Ok(());
    };
    if run_state != "blocked" {
        return Ok(());
    }
    let remaining_blocking: i64 = tx.query_row(
        "SELECT COUNT(*) FROM actions
         WHERE run_id = ?1
           AND state IN ('dispatching', 'in_flight', 'cancel_requested', 'outcome_unknown')
           AND disposition IS NULL",
        [run_id.to_string()],
        |row| row.get(0),
    )?;
    let next_run_rev = run_rev
        .checked_add(1)
        .ok_or_else(|| contract("workflow run revision exhausted"))?;
    let next_run_state = if remaining_blocking == 0 {
        "running"
    } else {
        "blocked"
    };
    tx.execute(
        "UPDATE workflow_runs SET state = ?1, revision = ?2 WHERE run_id = ?3",
        params![next_run_state, next_run_rev, run_id.to_string()],
    )?;
    let mut payload = Map::new();
    payload.insert(
        "action_id".to_owned(),
        Value::String(c.action_id.to_string()),
    );
    payload.insert(
        "resolution_kind".to_owned(),
        Value::String("dispose_terminal_release".to_owned()),
    );
    payload.insert(
        "remaining_unresolved_actions".to_owned(),
        Value::Number(remaining_blocking.into()),
    );
    payload.insert(
        "new_run_state".to_owned(),
        Value::String(next_run_state.to_owned()),
    );
    let next_rev_u64 = u64::try_from(next_run_rev).map_err(|_| contract("run revision invalid"))?;
    insert_disposition_event(
        tx,
        config,
        daemon,
        now,
        &DispositionEventSpec {
            aggregate_type: AggregateKind::WorkflowRun,
            aggregate_id: run_id.as_uuid(),
            aggregate_revision: Revision::new(next_rev_u64),
            event_type: "EffectOutcomeResolved",
            project_id: c.project_id,
            actor_id: &command.caller.actor_id,
            command_id: command.envelope.command_id,
            causation: DispositionCausation::Event(reconciled_event_id),
            correlation_id: c.terminal_id.as_uuid(),
            payload: &payload,
            outbox: &["clients", "scheduler"],
        },
    )?;
    Ok(())
}

#[derive(Clone, Copy)]
enum DispositionCausation<'a> {
    Command(ReceiptId),
    Event(&'a str),
}

struct DispositionEventSpec<'a, P: serde::Serialize> {
    aggregate_type: AggregateKind,
    aggregate_id: uuid::Uuid,
    aggregate_revision: Revision,
    event_type: &'static str,
    project_id: ProjectId,
    actor_id: &'a ActorId,
    command_id: CommandId,
    causation: DispositionCausation<'a>,
    correlation_id: uuid::Uuid,
    payload: &'a P,
    outbox: &'a [&'static str],
}

fn insert_disposition_event<P: serde::Serialize>(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    daemon: &DaemonStateRow,
    now: TimestampMs,
    spec: &DispositionEventSpec<'_, P>,
) -> Result<String, StoreError> {
    let event_id = config.id_generator.new_uuid().to_string();
    let payload_json = serde_json::to_string(spec.payload)?;
    let payload_hash = canonical_sha256(spec.payload)?;
    let agg_rev = integer(spec.aggregate_revision.as_u64())?;
    let (causation_kind, causation_id, causation_receipt_id) = match spec.causation {
        DispositionCausation::Command(receipt_id) => {
            let id = receipt_id.to_string();
            ("command", id.clone(), Some(id))
        }
        DispositionCausation::Event(parent_id) => ("event", parent_id.to_owned(), None),
    };
    tx.execute(
        "INSERT INTO events
         (event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
          event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
          recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
          command_actor_id, command_id, causation_kind, causation_id, causation_receipt_id,
          correlation_id)
         VALUES (?1, ?2, ?3, ?4, ?5,
          (SELECT COALESCE(MAX(event_ordinal) + 1, 0) FROM events
           WHERE aggregate_type = ?3 AND aggregate_id = ?4 AND aggregate_revision = ?5),
          ?6, 1, ?7, ?8, ?8, ?9, ?9, ?10, 'full', ?11, 'project', ?8, ?12, ?13, ?14, ?15, ?16)",
        params![
            event_id,
            daemon.stream_id.to_string(),
            spec.aggregate_type.as_str(),
            spec.aggregate_id.to_string(),
            agg_rev,
            spec.event_type,
            spec.project_id.to_string(),
            spec.actor_id.as_str(),
            now.as_i64(),
            payload_json,
            payload_hash.as_prefixed_str(),
            spec.command_id.to_string(),
            causation_kind,
            causation_id,
            causation_receipt_id,
            spec.correlation_id.to_string()
        ],
    )?;
    for dest in spec.outbox {
        tx.execute(
            "INSERT INTO outbox
             (event_id, destination, state, delivery_attempt, next_attempt_at_ms,
              authority_generation, consumer_version, delivery_key, rearm_count)
             VALUES (?1, ?2, 'pending', 0, ?3, ?4, ?5, ?6, 0)",
            params![
                event_id,
                dest,
                now.as_i64(),
                daemon.authority_generation.to_string(),
                config.consumer_version,
                format!("{event_id}:{dest}")
            ],
        )?;
    }
    Ok(event_id)
}

/// Verify the causal disposition event and historical proof object for reactivation.
pub(crate) fn verify_disposed_link(
    conn: &Connection,
    record: &TerminalReleaseRecord,
) -> Result<(), StoreError> {
    let c = &record.context;
    let dispatch = record
        .dispatch_id
        .ok_or_else(|| contract("disposed release has no dispatch"))?;
    let hash = record
        .observation_object_hash
        .ok_or_else(|| contract("disposed release has no observation proof"))?;
    let next_control_rev = c
        .control_revision
        .as_u64()
        .checked_add(1)
        .ok_or_else(|| contract("disposed release control revision invalid"))?;
    let linked: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM terminal_release_intents i
         JOIN events e ON e.event_id = i.disposition_event_id
         JOIN events r ON r.event_id = e.causation_id
         WHERE i.action_id = ?1 AND i.state = 'disposed' AND i.observation_object_hash = ?2
           AND e.event_type = ?3 AND e.aggregate_type = 'terminal_control'
           AND e.aggregate_id = ?4 AND e.aggregate_revision = ?5
           AND e.causation_kind = 'event' AND e.causation_receipt_id IS NULL
           AND r.event_type = 'ActionReconciled' AND r.aggregate_type = 'action'
           AND r.aggregate_id = ?1 AND r.causation_kind = 'command'
           AND (e.payload_state = 'tombstone'
             OR (json_extract(e.payload_json, '$.source_action_id') = ?1
                 AND json_extract(e.payload_json, '$.source_dispatch_id') = ?6
                 AND json_extract(e.payload_json, '$.source_receipt_id') = ?7
                 AND json_extract(e.payload_json, '$.observation_object_hash') = ?2)))",
        params![
            c.action_id.to_string(),
            hash.as_prefixed_str(),
            TERMINAL_RELEASE_DISPOSITION_EVENT,
            c.terminal_id.to_string(),
            integer(next_control_rev)?,
            dispatch.to_string(),
            c.receipt_id.to_string()
        ],
        |row| row.get(0),
    )?;
    if !linked {
        return Err(stale(
            "disposed terminal release lacks verified disposition link",
        ));
    }
    Ok(())
}

/// Read and verify the sealed historical observation backing a disposed release.
pub(crate) fn read_disposed_proof(
    conn: &Connection,
    config: &StoreConfig,
    record: &TerminalReleaseRecord,
    hash: Sha256Digest,
) -> Result<TerminalReleaseObservation, StoreError> {
    verify_disposed_link(conn, record)?;
    let dispatch = record
        .dispatch_id
        .ok_or_else(|| invalid("disposed release dispatch missing"))?;
    let source_field = format!("terminal_release_history:{dispatch}");
    let published: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM object_references f
         JOIN object_records o ON o.object_hash = f.object_hash
         WHERE f.owner_kind = 'action' AND f.owner_id = ?1 AND f.source_field = ?2
           AND f.object_hash = ?3 AND f.state = 'live' AND o.state = 'live')",
        params![
            record.context.action_id.to_string(),
            source_field,
            hash.as_prefixed_str()
        ],
        |row| row.get(0),
    )?;
    if !published {
        return Err(StoreError::EvidenceUnavailable(
            "disposed terminal release proof is unavailable".into(),
        ));
    }
    let bytes = read_verified_evidence_bytes_bounded(conn, config, hash, MAX_PROOF_BYTES)?;
    let observation: TerminalReleaseObservation = serde_json::from_slice(&bytes)?;
    if canonical_sha256(&observation)? != hash || observation.ack.key.dispatch_id != dispatch {
        return Err(contract(
            "disposed terminal release proof integrity differs",
        ));
    }
    validate_native(&record.context, record.context_digest, &observation)?;
    Ok(observation)
}

fn map_receipt_err(result: Result<(), StoreError>) -> Result<(), StoreError> {
    result.map_err(|error| match error {
        StoreError::InvalidArgument { message, .. } => StoreError::ContractViolation {
            reason: None,
            message,
        },
        other => other,
    })
}

fn map_contract_err<T>(result: Result<T, StoreError>) -> Result<T, StoreError> {
    result.map_err(|error| match error {
        StoreError::InvalidArgument { message, .. } => StoreError::ContractViolation {
            reason: None,
            message,
        },
        other => other,
    })
}
