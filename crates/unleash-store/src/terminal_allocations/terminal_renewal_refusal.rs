// SPDX-License-Identifier: Apache-2.0
//! Durable disposition of undispatched terminal intentions before any host or broker effect.
use super::control_read_conn;
use super::terminal_input_types::TerminalInputState;
use super::terminal_input_writer::read_input_conn;
use super::terminal_release::read_conn_release;
use super::terminal_release_types::TerminalReleaseState;
use super::terminal_renewal::read_renewal_conn;
use super::terminal_renewal_observation::{
    TerminalIntentEventTarget, append_intent_event, append_terminal_intent_event,
};
use super::terminal_renewal_types::{TerminalRenewalRecord, TerminalRenewalState};
use super::{TerminalControlState, integer, invalid, policy};
use crate::commands::read_daemon_state_conn;
use crate::{
    BrokerAuthorizationOutcome, BrokerPhase, DaemonStateRow, PolicyIsolationMode, StoreConfig,
    StoreError, UnleashStore, WriteCriticality,
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use unleash_domain::{
    ActionId, ActionState, ActorId, AuthorityGeneration, CommandId, DaemonEpoch, ProjectId,
    ReceiptId, Revision, Sha256Digest, TerminalId, TimestampMs,
};
use unleash_protocol::{EventCursor, RetryClass, canonical_sha256, canonicalize_to_vec};

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RefusalReason {
    DaemonSuperseded,
    PolicyChanged,
    AuthorizationDenied,
}

impl RefusalReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::DaemonSuperseded => "daemon_superseded",
            Self::PolicyChanged => "policy_changed",
            Self::AuthorizationDenied => "authorization_denied",
        }
    }
}

/// Canonical pre-dispatch refusal proof published for an undispatched terminal control transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalControlRefusalDisposition {
    /// Schema format version.
    pub schema_version: u32,
    /// Exact control action refused before dispatch.
    pub action_id: ActionId,
    /// Logical terminal target.
    pub terminal_id: TerminalId,
    /// Original wire command.
    pub command_id: CommandId,
    /// Original acceptance receipt.
    pub receipt_id: ReceiptId,
    /// Immutable control context digest.
    pub context_digest: Sha256Digest,
    /// Derived pre-dispatch refusal reason.
    pub reason: String,
}

pub(super) struct UndispatchedTerminalAction<'a> {
    pub(super) action_id: ActionId,
    pub(super) principal: &'a ActorId,
    pub(super) authority: AuthorityGeneration,
    pub(super) epoch: DaemonEpoch,
    pub(super) context_digest: Sha256Digest,
}

impl UndispatchedTerminalAction<'_> {
    pub(super) fn has_no_effect_markers(&self, tx: &Transaction<'_>) -> Result<bool, StoreError> {
        Ok(tx.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id=?1)
             AND NOT EXISTS(SELECT 1 FROM broker_dispatches WHERE action_id=?1)
             AND NOT EXISTS(SELECT 1 FROM broker_phase_records WHERE action_id=?1
                 AND (phase_key='dispatch' OR phase_key LIKE 'observation:%'))
             AND NOT EXISTS(SELECT 1 FROM actions a WHERE a.action_id=?1 AND
                (a.state NOT IN ('prepared','authorizing','authorized','denied','cancelled')
                 OR a.control_principal_id IS NOT ?2 OR a.authority_generation!=?3 OR a.daemon_epoch!=?4
                 OR NOT EXISTS(SELECT 1 FROM broker_intents i WHERE i.action_id=a.action_id
                               AND json_extract(i.intent_json,'$.payload_digest')=?5)))",
            params![
                self.action_id.to_string(),
                self.principal.as_str(),
                self.authority.to_string(),
                integer(self.epoch.as_u64())?,
                self.context_digest.to_string(),
            ],
            |row| row.get(0),
        )?)
    }

    pub(super) fn cancel_pending(
        &self,
        tx: &Transaction<'_>,
        state: Option<ActionState>,
    ) -> Result<(), StoreError> {
        if matches!(
            state,
            Some(ActionState::Prepared | ActionState::Authorizing | ActionState::Authorized)
        ) {
            let changed = tx.execute(
                "UPDATE actions SET state='cancelled',revision=revision+1
                 WHERE action_id=?1 AND state IN ('prepared','authorizing','authorized')
                 AND authority_generation=?2 AND daemon_epoch=?3 AND control_principal_id=?4
                 AND EXISTS(SELECT 1 FROM broker_intents i WHERE i.action_id=actions.action_id
                            AND json_extract(i.intent_json,'$.payload_digest')=?5)",
                params![
                    self.action_id.to_string(),
                    self.authority.to_string(),
                    integer(self.epoch.as_u64())?,
                    self.principal.as_str(),
                    self.context_digest.to_string(),
                ],
            )?;
            if changed != 1 {
                return Err(invalid(
                    "terminal refusal differs from its broker intention",
                ));
            }
        }
        Ok(())
    }
}

impl<'a> From<&'a TerminalRenewalRecord> for UndispatchedTerminalAction<'a> {
    fn from(record: &'a TerminalRenewalRecord) -> Self {
        let c = &record.context;
        Self {
            action_id: c.action_id,
            principal: &c.principal_id,
            authority: c.authority_generation,
            epoch: c.daemon_epoch,
            context_digest: record.context_digest,
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Uniform pre-dispatch refusal verification across renewal, release, input, and control intents"
)]
fn can_refuse_intent(
    tx: &Transaction<'_>,
    action_id: ActionId,
    principal: &ActorId,
    authority: AuthorityGeneration,
    epoch: DaemonEpoch,
    context_digest: Sha256Digest,
    is_prepared_undispatched: bool,
    broker_action_state: Option<ActionState>,
) -> Result<bool, StoreError> {
    if !is_prepared_undispatched
        || !matches!(
            broker_action_state,
            None | Some(
                ActionState::Prepared
                    | ActionState::Authorizing
                    | ActionState::Authorized
                    | ActionState::Denied
            )
        )
    {
        return Ok(false);
    }
    UndispatchedTerminalAction {
        action_id,
        principal,
        authority,
        epoch,
        context_digest,
    }
    .has_no_effect_markers(tx)
}

fn can_refuse(tx: &Transaction<'_>, record: &TerminalRenewalRecord) -> Result<bool, StoreError> {
    let c = &record.context;
    can_refuse_intent(
        tx,
        c.action_id,
        &c.principal_id,
        c.authority_generation,
        c.daemon_epoch,
        record.context_digest,
        record.state == TerminalRenewalState::Prepared
            && record.dispatch_id.is_none()
            && record.broker_dispatch_id.is_none(),
        record.broker_action_state,
    )
}

fn has_completed_human_denial(
    tx: &Transaction<'_>,
    action_id: ActionId,
    context_digest: Sha256Digest,
) -> Result<bool, StoreError> {
    Ok(tx.query_row(
        "SELECT EXISTS(
             SELECT 1
             FROM actions a
             JOIN approval_resolutions r ON r.action_id = a.action_id
             JOIN command_receipts c ON c.receipt_id = r.command_receipt_id
             WHERE a.action_id = ?1
               AND a.state = 'denied'
               AND a.authorization_ref IS NULL
               AND r.decision = 'deny'
               AND r.payload_digest = a.payload_hash
               AND r.payload_digest = ?2
               AND c.command_type = 'ResolveActionApproval'
               AND c.state = 'completed'
         )",
        params![action_id.to_string(), context_digest.as_prefixed_str()],
        |row| row.get(0),
    )?)
}

fn latest_evaluation_id(
    tx: &Transaction<'_>,
    action_id: ActionId,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_row(
            "SELECT evaluation_id FROM broker_evaluations WHERE action_id = ?1 ORDER BY ordinal DESC LIMIT 1",
            [action_id.to_string()],
            |row| row.get(0),
        )
        .optional()?)
}

fn authorization_denied_proof(
    tx: &Transaction<'_>,
    target_action: ActionId,
    context_digest: Sha256Digest,
    broker_action_state: Option<ActionState>,
    allow_human_denial: bool,
) -> Result<Option<(RefusalReason, Option<String>)>, StoreError> {
    if broker_action_state != Some(ActionState::Denied) {
        return Ok(None);
    }
    let persisted: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT e.evaluation_id, e.state, p.phase_json, p.phase_digest
             FROM broker_phase_records p
             JOIN broker_evaluations e ON e.evaluation_id=p.evaluation_id AND e.action_id=p.action_id
             WHERE p.action_id=?1 AND p.phase_key='authorization' AND e.state IN ('denied','approval_required')
              AND NOT EXISTS(SELECT 1 FROM broker_evaluations n WHERE n.action_id=e.action_id AND n.ordinal>e.ordinal)",
            [target_action.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((eval_id, eval_state, encoded, digest)) = persisted else {
        return Ok(None);
    };
    let phase: serde_json::Value = serde_json::from_str(&encoded)?;
    if canonical_sha256(&phase)?.to_string() != digest {
        return Err(invalid("terminal authorization proof digest differs"));
    }
    let Some(phase) = phase.get("phase") else {
        return Err(invalid("terminal authorization lacks a phase"));
    };
    let phase: BrokerPhase = serde_json::from_value(phase.clone())?;
    match (eval_state.as_str(), phase) {
        (
            "denied",
            BrokerPhase::Authorization {
                action_id,
                outcome: BrokerAuthorizationOutcome::Failed { failure },
                ..
            },
        ) if action_id == target_action && failure.retry_class == RetryClass::Never => {
            Ok(Some((RefusalReason::AuthorizationDenied, Some(eval_id))))
        }
        (
            "approval_required",
            BrokerPhase::Authorization {
                action_id,
                outcome: BrokerAuthorizationOutcome::ApprovalRequired { .. },
                ..
            },
        ) if allow_human_denial
            && action_id == target_action
            && has_completed_human_denial(tx, target_action, context_digest)? =>
        {
            Ok(Some((RefusalReason::AuthorizationDenied, Some(eval_id))))
        }
        _ => Ok(None),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Shared pre-dispatch policy/authorization reason derivation"
)]
fn derive_pre_dispatch_refusal(
    tx: &Transaction<'_>,
    action_id: ActionId,
    project_id: ProjectId,
    policy_revision: Revision,
    security_policy_digest: Sha256Digest,
    context_digest: Sha256Digest,
    broker_action_state: Option<ActionState>,
    allow_human_denial: bool,
    check_isolation: bool,
) -> Result<Option<(RefusalReason, Option<String>)>, StoreError> {
    let isolation_changed = if check_isolation {
        crate::policies_secrets::read_policy_summary_conn(tx, Some(project_id))?
            .effective_isolation_mode
            != PolicyIsolationMode::Standard
    } else {
        false
    };
    if policy(tx, project_id)? != (policy_revision, security_policy_digest) || isolation_changed {
        return Ok(Some((
            RefusalReason::PolicyChanged,
            latest_evaluation_id(tx, action_id)?,
        )));
    }
    authorization_denied_proof(
        tx,
        action_id,
        context_digest,
        broker_action_state,
        allow_human_denial,
    )
}

fn current_reason(
    tx: &Transaction<'_>,
    record: &TerminalRenewalRecord,
) -> Result<Option<RefusalReason>, StoreError> {
    let c = &record.context;
    derive_pre_dispatch_refusal(
        tx,
        c.action_id,
        c.project_id,
        c.policy_revision,
        c.security_policy_digest,
        record.context_digest,
        record.broker_action_state,
        true,
        false,
    )
    .map(|opt| opt.map(|(reason, _)| reason))
}

pub(super) fn refuse_tx(
    tx: &Transaction<'_>,
    authority: (&StoreConfig, &DaemonStateRow),
    now: TimestampMs,
    record: &TerminalRenewalRecord,
    reason: RefusalReason,
) -> Result<EventCursor, StoreError> {
    let (config, daemon) = authority;
    if !can_refuse(tx, record)? {
        return Err(invalid(
            "terminal intention has a dispatch, observation or pending decision",
        ));
    }
    let c = &record.context;
    UndispatchedTerminalAction::from(record).cancel_pending(tx, record.broker_action_state)?;
    let payload = serde_json::json!({
        "action_id": c.action_id, "command_id": c.command_id, "receipt_id": c.receipt_id,
        "terminal_id": c.terminal_id, "context_digest": record.context_digest, "reason": reason,
        "operation": if c.resize.is_some() { "resize" } else { "renewal" }
    });
    let (event, cursor) = append_intent_event(
        tx,
        config,
        daemon,
        now,
        record,
        "TerminalControlDispatchRefused",
        &payload,
    )?;
    let changed = tx.execute(
        "UPDATE terminal_renewal_intents SET refusal_event_id=?2,revision=revision+1
         WHERE action_id=?1 AND state='prepared' AND revision=?3
           AND refusal_event_id IS NULL AND dispatch_id IS NULL",
        params![
            c.action_id.to_string(),
            event,
            integer(record.revision.as_u64())?
        ],
    )?;
    if changed != 1 {
        return Err(invalid("terminal refusal lost its pending intention"));
    }
    Ok(cursor)
}

impl UnleashStore {
    /// Record a definite pre-dispatch refusal of the exact current intention.
    ///
    /// The transaction derives the reason from durable policy or authorization
    /// facts. A missing reason, a durable dispatch or a previous disposition
    /// returns no new event.
    ///
    /// # Errors
    /// A storage error or an inconsistency in the matching intention is reported.
    pub fn dispose_undispatched_terminal_renewal(
        &self,
        action: ActionId,
        digest: Sha256Digest,
    ) -> Result<Option<EventCursor>, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let d = read_daemon_state_conn(tx)?;
            let Some(record) = read_renewal_conn(tx, action)? else {
                return Ok(None);
            };
            let c = &record.context;
            if record.context_digest != digest
                || c.authority_generation != d.authority_generation
                || c.daemon_epoch != d.daemon_epoch
                || c.daemon_boot_identity != d.boot_identity
                || !can_refuse(tx, &record)?
            {
                return Ok(None);
            }
            let Some(reason) = current_reason(tx, &record)? else {
                return Ok(None);
            };
            refuse_tx(tx, (&config, &d), now, &record, reason).map(Some)
        })
    }
}

struct PreparedIntentCheck<'a> {
    action_id: ActionId,
    command_id: CommandId,
    receipt_id: ReceiptId,
    terminal_id: TerminalId,
    actor_id: &'a ActorId,
    principal_id: &'a ActorId,
    project_id: ProjectId,
    policy_revision: Revision,
    security_policy_digest: Sha256Digest,
    authority_generation: AuthorityGeneration,
    daemon_epoch: DaemonEpoch,
    daemon_boot_identity: &'a str,
    context_digest: Sha256Digest,
    revision: Revision,
    is_prepared: bool,
    broker_action_state: Option<ActionState>,
}

fn verify_and_derive_refusal(
    tx: &Transaction<'_>,
    d: &DaemonStateRow,
    expected_digest: Sha256Digest,
    check: &PreparedIntentCheck<'_>,
) -> Result<Option<(RefusalReason, Option<String>)>, StoreError> {
    if check.context_digest != expected_digest
        || check.authority_generation != d.authority_generation
        || check.daemon_epoch != d.daemon_epoch
        || check.daemon_boot_identity != d.boot_identity
        || !can_refuse_intent(
            tx,
            check.action_id,
            check.principal_id,
            check.authority_generation,
            check.daemon_epoch,
            check.context_digest,
            check.is_prepared,
            check.broker_action_state,
        )?
    {
        return Ok(None);
    }
    derive_pre_dispatch_refusal(
        tx,
        check.action_id,
        check.project_id,
        check.policy_revision,
        check.security_policy_digest,
        check.context_digest,
        check.broker_action_state,
        false,
        true,
    )
}

fn cancel_and_append_refusal_event(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    d: &DaemonStateRow,
    now: TimestampMs,
    check: &PreparedIntentCheck<'_>,
    reason: RefusalReason,
    operation: &'static str,
) -> Result<unleash_protocol::EventEnvelope, StoreError> {
    UndispatchedTerminalAction {
        action_id: check.action_id,
        principal: check.principal_id,
        authority: check.authority_generation,
        epoch: check.daemon_epoch,
        context_digest: check.context_digest,
    }
    .cancel_pending(tx, check.broker_action_state)?;
    let payload = serde_json::json!({
        "action_id": check.action_id,
        "command_id": check.command_id,
        "receipt_id": check.receipt_id,
        "terminal_id": check.terminal_id,
        "context_digest": check.context_digest,
        "reason": reason,
        "operation": operation,
    });
    append_terminal_intent_event(
        tx,
        config,
        d,
        now,
        TerminalIntentEventTarget {
            action: check.action_id,
            project: check.project_id,
            actor: check.actor_id,
            receipt: check.receipt_id,
            terminal: check.terminal_id,
            previous_revision: check.revision,
        },
        "TerminalControlDispatchRefused",
        &payload,
    )
}

fn verify_control_disposition_proof(
    tx: &Transaction<'_>,
    config: &StoreConfig,
    check: &PreparedIntentCheck<'_>,
    reason: RefusalReason,
    observation_object_hash: Sha256Digest,
) -> Result<(), StoreError> {
    let published: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM object_references f JOIN object_records o ON o.object_hash=f.object_hash
         WHERE f.owner_kind='terminal_control_disposition' AND f.owner_id=?1
           AND f.source_field='disposition' AND f.object_hash=?2 AND f.state='live' AND o.state='live')",
        params![check.action_id.to_string(), observation_object_hash.to_string()],
        |row| row.get(0),
    )?;
    if !published {
        return Err(invalid(
            "terminal control disposition object is not published",
        ));
    }
    let bytes = crate::objects::read_verified_evidence_bytes_bounded(
        tx,
        config,
        observation_object_hash,
        65_536,
    )?;
    let proof: TerminalControlRefusalDisposition = serde_json::from_slice(&bytes)?;
    let expected_proof = TerminalControlRefusalDisposition {
        schema_version: 1,
        action_id: check.action_id,
        terminal_id: check.terminal_id,
        command_id: check.command_id,
        receipt_id: check.receipt_id,
        context_digest: check.context_digest,
        reason: reason.as_str().to_owned(),
    };
    if proof != expected_proof
        || canonicalize_to_vec(&proof)? != bytes
        || canonical_sha256(&proof)? != observation_object_hash
    {
        return Err(invalid("terminal control disposition proof differs"));
    }
    Ok(())
}

impl UnleashStore {
    /// Record a definite pre-dispatch refusal for a prepared `terminal_input_intents` row.
    ///
    /// Returns an `EventCursor` when `state` transitioned `prepared -> not_dispatched`, or `None`
    /// when a dispatch/observation marker already exists, authorization is still retryable, or no
    /// definite policy/authorization refusal is committed.
    ///
    /// # Errors
    /// Returns a storage or ledger integrity error.
    pub fn dispose_undispatched_terminal_input(
        &self,
        action: ActionId,
        digest: Sha256Digest,
    ) -> Result<Option<EventCursor>, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let d = read_daemon_state_conn(tx)?;
            let Some(record) = read_input_conn(tx, action)? else {
                return Ok(None);
            };
            let c = &record.context;
            let check = PreparedIntentCheck {
                action_id: c.action_id,
                command_id: c.command_id,
                receipt_id: c.receipt_id,
                terminal_id: c.terminal_id,
                actor_id: &c.actor_id,
                principal_id: &c.principal_id,
                project_id: c.project_id,
                policy_revision: c.policy_revision,
                security_policy_digest: c.security_policy_digest,
                authority_generation: c.authority_generation,
                daemon_epoch: c.daemon_epoch,
                daemon_boot_identity: &c.daemon_boot_identity,
                context_digest: record.context_digest,
                revision: record.revision,
                is_prepared: record.state == TerminalInputState::Prepared
                    && record.dispatch_id.is_none()
                    && record.broker_dispatch_id.is_none(),
                broker_action_state: record.broker_action_state,
            };
            let Some((reason, evaluation_id)) = verify_and_derive_refusal(tx, &d, digest, &check)?
            else {
                return Ok(None);
            };
            let evaluation_marker =
                evaluation_id.unwrap_or_else(|| format!("policy_refusal:{}", c.action_id));
            let event =
                cancel_and_append_refusal_event(tx, &config, &d, now, &check, reason, "input")?;
            let changed = tx.execute(
                "UPDATE terminal_input_intents
                 SET state='not_dispatched', disposition_evaluation_id=?2, revision=revision+1
                 WHERE action_id=?1 AND state='prepared' AND revision=?3 AND dispatch_id IS NULL",
                params![
                    c.action_id.to_string(),
                    evaluation_marker,
                    integer(record.revision.as_u64())?
                ],
            )?;
            if changed != 1 {
                return Err(invalid("terminal input refusal lost its pending intention"));
            }
            Ok(Some(EventCursor::new(event.stream_id, event.sequence)))
        })
    }

    /// Record a definite pre-dispatch refusal for a prepared `terminal_release_intents` row.
    ///
    /// Transitions `prepared -> not_dispatched` with a `TerminalControlDispatchRefused` event so the
    /// terminal is never left wedged after a definite policy or Guard refusal.
    ///
    /// # Errors
    /// Returns a storage or ledger integrity error.
    pub fn dispose_undispatched_terminal_release(
        &self,
        action: ActionId,
        digest: Sha256Digest,
    ) -> Result<Option<EventCursor>, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let d = read_daemon_state_conn(tx)?;
            let Some(record) = read_conn_release(tx, action)? else {
                return Ok(None);
            };
            let c = &record.context;
            let check = PreparedIntentCheck {
                action_id: c.action_id,
                command_id: c.command_id,
                receipt_id: c.receipt_id,
                terminal_id: c.terminal_id,
                actor_id: &c.actor_id,
                principal_id: &c.principal_id,
                project_id: c.project_id,
                policy_revision: c.policy_revision,
                security_policy_digest: c.security_policy_digest,
                authority_generation: c.authority_generation,
                daemon_epoch: c.daemon_epoch,
                daemon_boot_identity: &c.daemon_boot_identity,
                context_digest: record.context_digest,
                revision: record.revision,
                is_prepared: record.state == TerminalReleaseState::Prepared
                    && record.dispatch_id.is_none()
                    && record.broker_dispatch_id.is_none(),
                broker_action_state: record.broker_action_state,
            };
            let Some((reason, _)) = verify_and_derive_refusal(tx, &d, digest, &check)? else {
                return Ok(None);
            };
            let event =
                cancel_and_append_refusal_event(tx, &config, &d, now, &check, reason, "release")?;
            let changed = tx.execute(
                "UPDATE terminal_release_intents
                 SET state='not_dispatched', refusal_event_id=?2, revision=revision+1
                 WHERE action_id=?1 AND state='prepared' AND revision=?3 AND dispatch_id IS NULL",
                params![
                    c.action_id.to_string(),
                    event.event_id.to_string(),
                    integer(record.revision.as_u64())?
                ],
            )?;
            if changed != 1 {
                return Err(invalid(
                    "terminal release refusal lost its pending intention",
                ));
            }
            Ok(Some(EventCursor::new(event.stream_id, event.sequence)))
        })
    }

    /// Derive whether a prepared `terminal_control_intents` transfer is definitely refused before dispatch.
    ///
    /// # Errors
    /// Returns a storage or ledger integrity error.
    pub fn inspect_terminal_control_refusal(
        &self,
        action: ActionId,
        digest: Sha256Digest,
    ) -> Result<Option<TerminalControlRefusalDisposition>, StoreError> {
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, _| {
            let d = read_daemon_state_conn(tx)?;
            let Some(record) = control_read_conn(tx, action)? else {
                return Ok(None);
            };
            let c = &record.context;
            let check = PreparedIntentCheck {
                action_id: c.action_id,
                command_id: c.command_id,
                receipt_id: c.receipt_id,
                terminal_id: c.terminal_id,
                actor_id: &c.actor_id,
                principal_id: &c.principal_id,
                project_id: c.project_id,
                policy_revision: c.policy_revision,
                security_policy_digest: c.security_policy_digest,
                authority_generation: c.authority_generation,
                daemon_epoch: c.daemon_epoch,
                daemon_boot_identity: &c.daemon_boot_identity,
                context_digest: record.context_digest,
                revision: record.revision,
                is_prepared: record.state == TerminalControlState::Prepared
                    && record.dispatch_id.is_none()
                    && record.broker_dispatch_id.is_none(),
                broker_action_state: record.broker_action_state,
            };
            let Some((reason, _)) = verify_and_derive_refusal(tx, &d, digest, &check)? else {
                return Ok(None);
            };
            Ok(Some(TerminalControlRefusalDisposition {
                schema_version: 1,
                action_id: c.action_id,
                terminal_id: c.terminal_id,
                command_id: c.command_id,
                receipt_id: c.receipt_id,
                context_digest: record.context_digest,
                reason: reason.as_str().to_owned(),
            }))
        })
    }

    /// Dispose an undispatched `terminal_control_intents` row after publishing its canonical refusal object.
    ///
    /// # Errors
    /// Returns a storage, missing/corrupt published object, or integrity error.
    pub fn dispose_undispatched_terminal_control(
        &self,
        action: ActionId,
        digest: Sha256Digest,
        observation_object_hash: Sha256Digest,
    ) -> Result<Option<EventCursor>, StoreError> {
        let config = self.config().clone();
        self.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let d = read_daemon_state_conn(tx)?;
            let Some(record) = control_read_conn(tx, action)? else {
                return Ok(None);
            };
            let c = &record.context;
            let check = PreparedIntentCheck {
                action_id: c.action_id,
                command_id: c.command_id,
                receipt_id: c.receipt_id,
                terminal_id: c.terminal_id,
                actor_id: &c.actor_id,
                principal_id: &c.principal_id,
                project_id: c.project_id,
                policy_revision: c.policy_revision,
                security_policy_digest: c.security_policy_digest,
                authority_generation: c.authority_generation,
                daemon_epoch: c.daemon_epoch,
                daemon_boot_identity: &c.daemon_boot_identity,
                context_digest: record.context_digest,
                revision: record.revision,
                is_prepared: record.state == TerminalControlState::Prepared
                    && record.dispatch_id.is_none()
                    && record.broker_dispatch_id.is_none(),
                broker_action_state: record.broker_action_state,
            };
            let Some((reason, _)) = verify_and_derive_refusal(tx, &d, digest, &check)? else {
                return Ok(None);
            };
            verify_control_disposition_proof(tx, &config, &check, reason, observation_object_hash)?;
            let event =
                cancel_and_append_refusal_event(tx, &config, &d, now, &check, reason, "control")?;
            let changed = tx.execute(
                "UPDATE terminal_control_intents
                 SET state='disposed', observation_object_hash=?2, revision=revision+1
                 WHERE action_id=?1 AND state='prepared' AND revision=?3 AND dispatch_id IS NULL",
                params![
                    c.action_id.to_string(),
                    observation_object_hash.to_string(),
                    integer(record.revision.as_u64())?
                ],
            )?;
            if changed != 1 {
                return Err(invalid(
                    "terminal control refusal lost its pending intention",
                ));
            }
            Ok(Some(EventCursor::new(event.stream_id, event.sequence)))
        })
    }
}
