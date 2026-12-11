// SPDX-License-Identifier: Apache-2.0
//! Closed projection of broker phases to the durable Store writer.
//!
//! This adapter does not start an executor. Human decisions and observations
//! requiring evidence remain closed until their verifiers exist.

use crate::ipc::{DaemonRuntimeState, publish_committed_events_ordered};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use unleash_action_broker::journal::PendingAuthorization;
use unleash_action_broker::{
    ActionBrokerError, ActionIntent, ActionProvenance, AuthorizationCause, AuthorizationDecision,
    AuthorizationEvaluation, AuthorizationOutcome, BoxFuture, BrokerJournalEntry,
    BrokerJournalError, BrokerJournalPort, EffectsClass, ExecutorKind, NormalizedResourceRef,
    ObservationCause, SharedGovernanceSnapshot, SharedSubjectGovernanceStatus, SubjectKind,
};
use unleash_domain::{ActionId, ActionOrigin, ActionState, Fence, ProjectId, ReceiptId, Revision};
use unleash_protocol::{ReasonCode, canonical_sha256, worktrees::is_worktree_branch_ref};
use unleash_store::{
    BrokerActionReceipt, BrokerAuthorizationCause, BrokerAuthorizationDecision,
    BrokerAuthorizationFailure, BrokerAuthorizationOutcome, BrokerCause, BrokerEvaluation,
    BrokerExecutor, BrokerIntent, BrokerObservationCause, BrokerPhase, BrokerPhaseRequest,
    PREPARE_INTEGRATION_WORKTREE_VERB, SubjectStatus, UnleashStore,
};

type TerminalLaunchObservationSlot =
    std::sync::Mutex<Option<unleash_store::terminal_allocations::TerminalLaunchObservation>>;
type TerminalControlObservationSlot =
    std::sync::Mutex<Option<unleash_store::terminal_allocations::TerminalControlObservation>>;
type TerminalInputObservationSlot = std::sync::Mutex<
    Option<unleash_store::terminal_allocations::terminal_input_types::TerminalInputObservation>,
>;
type TerminalRenewalObservationSlot = std::sync::Mutex<
    Option<unleash_store::terminal_allocations::terminal_renewal_types::TerminalRenewalObservation>,
>;
type TerminalReleaseObservationSlot = std::sync::Mutex<
    Option<unleash_store::terminal_allocations::terminal_release_types::TerminalReleaseObservation>,
>;

/// Broker journal backed by a durable Store port.
pub(crate) struct SqliteBrokerJournal {
    store: Arc<UnleashStore>,
    runtime: Option<Weak<DaemonRuntimeState>>,
    sync_epoch_bump: AtomicU64,
    terminal_observation: Option<Arc<TerminalLaunchObservationSlot>>,
    terminal_control_observation: Option<Arc<TerminalControlObservationSlot>>,
    terminal_input_observation: Option<Arc<TerminalInputObservationSlot>>,
    terminal_renewal_observation: Option<Arc<TerminalRenewalObservationSlot>>,
    terminal_release_observation: Option<Arc<TerminalReleaseObservationSlot>>,
}

impl SqliteBrokerJournal {
    /// Connect the journal to its Store port. This does not activate effects.
    #[must_use]
    pub(crate) fn new(runtime: &Arc<DaemonRuntimeState>) -> Self {
        Self {
            store: Arc::clone(&runtime.store),
            runtime: Some(Arc::downgrade(runtime)),
            sync_epoch_bump: AtomicU64::new(0),
            terminal_observation: None,
            terminal_control_observation: None,
            terminal_input_observation: None,
            terminal_renewal_observation: None,
            terminal_release_observation: None,
        }
    }

    #[cfg(test)]
    fn for_store_test(store: Arc<UnleashStore>) -> Self {
        Self {
            store,
            runtime: None,
            sync_epoch_bump: AtomicU64::new(0),
            terminal_observation: None,
            terminal_control_observation: None,
            terminal_input_observation: None,
            terminal_renewal_observation: None,
            terminal_release_observation: None,
        }
    }

    pub(crate) fn with_terminal_observation(
        runtime: &Arc<DaemonRuntimeState>,
        slot: Arc<TerminalLaunchObservationSlot>,
    ) -> Self {
        let mut journal = Self::new(runtime);
        journal.terminal_observation = Some(slot);
        journal
    }

    pub(crate) fn with_terminal_control_observation(
        runtime: &Arc<DaemonRuntimeState>,
        slot: Arc<TerminalControlObservationSlot>,
    ) -> Self {
        let mut journal = Self::new(runtime);
        journal.terminal_control_observation = Some(slot);
        journal
    }

    pub(crate) fn with_terminal_input_observation(
        runtime: &Arc<DaemonRuntimeState>,
        slot: Arc<TerminalInputObservationSlot>,
    ) -> Self {
        let mut journal = Self::new(runtime);
        journal.terminal_input_observation = Some(slot);
        journal
    }

    pub(crate) fn with_terminal_renewal_observation(
        runtime: &Arc<DaemonRuntimeState>,
        slot: Arc<TerminalRenewalObservationSlot>,
    ) -> Self {
        let mut journal = Self::new(runtime);
        journal.terminal_renewal_observation = Some(slot);
        journal
    }

    pub(crate) fn with_terminal_release_observation(
        runtime: &Arc<DaemonRuntimeState>,
        slot: Arc<TerminalReleaseObservationSlot>,
    ) -> Self {
        let mut journal = Self::new(runtime);
        journal.terminal_release_observation = Some(slot);
        journal
    }

    fn project_entry(
        &self,
        entry: &BrokerJournalEntry,
    ) -> Result<(BrokerEvaluation, BrokerIntent, BrokerPhase), BrokerJournalError> {
        if self.terminal_observation.is_some()
            || self.terminal_control_observation.is_some()
            || self.terminal_input_observation.is_some()
            || self.terminal_renewal_observation.is_some()
            || self.terminal_release_observation.is_some()
        {
            project_terminal(entry)
        } else {
            project(entry)
        }
    }
}

fn intention(intent: &ActionIntent) -> Result<BrokerIntent, BrokerJournalError> {
    // Invocation and replay parents have no qualified producers yet.
    // REQ-MODEL-015 REQ-SEC-003 : seule une sonde de génération distante porte une référence
    // secrète, opaque et propre à son profil. Le writer la recoupe avec la préparation et le
    // placement avant toute phase ; le courtier ne la résout qu'après autorisation.
    let conversation = intent.subject.kind() == SubjectKind::Invocation
        && matches!(
            intent.verb.as_str(),
            "model.ollama.chat" | "model.conversation.remote"
        );
    let probe_secret = intent.verb == unleash_store::PROVIDER_PROBE_VERB
        || intent.verb == "model.provider.inventory"
        || conversation;
    if (intent.subject.kind() != SubjectKind::ControlPlane && !conversation)
        || !matches!(intent.provenance, ActionProvenance::EngineInternal)
        || (!intent.secret_refs.is_empty() && !probe_secret)
    {
        return Err(BrokerJournalError);
    }
    let principal_id = intent.subject.principal_id().clone();
    let cause_ref = intent.subject.cause_ref();
    let cause = if let Some(id) = cause_ref.strip_prefix("receipt:") {
        let receipt_id: ReceiptId = id.parse().map_err(|_| BrokerJournalError)?;
        if format!("receipt:{receipt_id}") != cause_ref {
            return Err(BrokerJournalError);
        }
        BrokerCause::CommandReceipt { receipt_id }
    } else if let Some(id) = cause_ref.strip_prefix("event:") {
        let event_id = uuid::Uuid::parse_str(id).map_err(|_| BrokerJournalError)?;
        if format!("event:{event_id}") != cause_ref {
            return Err(BrokerJournalError);
        }
        BrokerCause::Event { event_id }
    } else {
        return Err(BrokerJournalError);
    };
    let value = serde_json::to_value(intent).map_err(|_| BrokerJournalError)?;
    let intent_digest = canonical_sha256(&value).map_err(|_| BrokerJournalError)?;
    let manifest = value.as_object().cloned().ok_or(BrokerJournalError)?;
    Ok(BrokerIntent {
        action_id: intent.action_id,
        origin: if conversation {
            ActionOrigin::Invocation {
                invocation_id: intent.subject.invocation_id().ok_or(BrokerJournalError)?,
                attempt_id: intent.subject.attempt_id().ok_or(BrokerJournalError)?,
            }
        } else {
            ActionOrigin::ControlPlane {
                control_principal_id: principal_id.clone(),
            }
        },
        principal_id,
        cause,
        project_id: intent.project_id,
        payload_digest: intent.payload_digest,
        scope_revision: intent.scope_revision,
        policy_revision: intent.policy_revision,
        lineage_fence: intent.lineage_fence,
        action_deadline: intent.action_deadline,
        reconcile_strategy: intent.reconcile_strategy,
        manifest,
        intent_digest,
    })
}

#[cfg(test)]
#[path = "broker_journal_sqlite_tests.rs"]
mod sqlite_tests;

#[cfg(test)]
#[path = "terminal_unknown_sqlite_tests.rs"]
mod terminal_unknown_sqlite_tests;

pub(crate) fn decision(
    d: &AuthorizationDecision,
) -> Result<BrokerAuthorizationDecision, BrokerJournalError> {
    Ok(BrokerAuthorizationDecision {
        action_id: d.action_id,
        evaluation_id: d.evaluation_id,
        source_evaluation_id: d.source_evaluation_id,
        decision_ref: d.decision_ref.as_str().to_owned(),
        policy_revision: d.policy_revision,
        scope_revision: d.scope_revision,
        payload_digest: d.payload_digest,
        expiry: d.expiry,
        applied_obligations: d
            .applied_obligations
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()
            .map_err(|_| BrokerJournalError)?,
        fallback_policy_ref: d.fallback_policy_ref.clone(),
        from_cache: d.from_cache,
        executor: match d.executor {
            ExecutorKind::Unleash => BrokerExecutor::Unleash,
            ExecutorKind::Guard => BrokerExecutor::Guard,
        },
    })
}

fn receipt(value: &unleash_action_broker::ActionReceipt) -> BrokerActionReceipt {
    BrokerActionReceipt {
        action_id: value.action_id,
        evaluation_id: value.evaluation_id,
        dispatch_id: value.dispatch_id,
        decision_ref: value.decision_ref.as_str().to_owned(),
        state: value.state,
        output_digest: value.output_digest,
        enforcement_refs: value.enforcement_refs.clone(),
        remote_audit_ref: value.remote_audit_ref.clone(),
        remote_audit_unavailable: value.remote_audit_unavailable,
        observed_at_ms: value.observed_at_ms,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Projection exhaustive et contrôles de corrélation des quatre phases"
)]
pub(crate) fn project(
    entry: &BrokerJournalEntry,
) -> Result<(BrokerEvaluation, BrokerIntent, BrokerPhase), BrokerJournalError> {
    let (evaluation, source) = match entry {
        BrokerJournalEntry::Authorizing { evaluation, intent }
        | BrokerJournalEntry::Authorization {
            evaluation, intent, ..
        }
        | BrokerJournalEntry::Dispatch {
            evaluation, intent, ..
        }
        | BrokerJournalEntry::Observation {
            evaluation, intent, ..
        } => (evaluation, intent),
    };
    let intent = intention(source)?;
    let phase = match entry {
        BrokerJournalEntry::Authorizing { .. } => BrokerPhase::Authorizing {
            intent: intent.clone(),
        },
        BrokerJournalEntry::Authorization {
            cause,
            outcome,
            retry_not_before_ms,
            ..
        } => {
            let projected_cause = match cause {
                AuthorizationCause::Evaluation => BrokerAuthorizationCause::Evaluation,
                AuthorizationCause::HumanApproval {
                    actor_id,
                    decision_receipt_id,
                    decision_command_digest,
                    approval_scope,
                } => {
                    if evaluation.previous_evaluation_id.is_none()
                        || matches!(outcome, Ok(AuthorizationOutcome::ApprovalRequired { .. }))
                    {
                        return Err(BrokerJournalError);
                    }
                    BrokerAuthorizationCause::HumanApproval {
                        actor_id: actor_id.clone(),
                        decision_receipt_id: *decision_receipt_id,
                        decision_command_digest: *decision_command_digest,
                        approval_scope: *approval_scope,
                    }
                }
            };
            if retry_not_before_ms.is_some()
                != matches!(outcome, Err(ActionBrokerError::GuardUnavailable { .. }))
            {
                return Err(BrokerJournalError);
            }
            let outcome = match outcome {
                Ok(AuthorizationOutcome::Authorized(d)) => {
                    if d.action_id != intent.action_id
                        || d.evaluation_id != evaluation.evaluation_id
                    {
                        return Err(BrokerJournalError);
                    }
                    BrokerAuthorizationOutcome::Authorized {
                        decision: decision(d)?,
                    }
                }
                Ok(AuthorizationOutcome::ApprovalRequired {
                    evaluation_id,
                    action_id,
                    approval_scope,
                    decision_ref,
                    approval_digest,
                    expires_at_ms,
                    revision,
                }) => {
                    if *action_id != intent.action_id || *evaluation_id != evaluation.evaluation_id
                    {
                        return Err(BrokerJournalError);
                    }
                    BrokerAuthorizationOutcome::ApprovalRequired {
                        action_id: *action_id,
                        approval_scope: *approval_scope,
                        decision_ref: decision_ref.as_str().to_owned(),
                        approval_digest: *approval_digest,
                        expires_at_ms: *expires_at_ms,
                        revision: *revision,
                    }
                }
                Err(error) => BrokerAuthorizationOutcome::Failed {
                    failure: BrokerAuthorizationFailure {
                        code: error.error_code(),
                        reason_code: error.reason_code(),
                        retry_class: error.retry_class(),
                        details_ref: None,
                        retry_not_before_ms: *retry_not_before_ms,
                    },
                },
            };
            BrokerPhase::Authorization {
                action_id: intent.action_id,
                intent_digest: intent.intent_digest,
                outcome,
                cause: projected_cause,
            }
        }
        BrokerJournalEntry::Dispatch {
            decision: d,
            dispatch_id,
            fence,
            ..
        } => {
            if d.action_id != intent.action_id
                || d.evaluation_id != evaluation.evaluation_id
                || *fence != intent.lineage_fence
            {
                return Err(BrokerJournalError);
            }
            BrokerPhase::Dispatch {
                action_id: intent.action_id,
                intent_digest: intent.intent_digest,
                decision: decision(d)?,
                dispatch_id: *dispatch_id,
                fence: *fence,
            }
        }
        BrokerJournalEntry::Observation {
            receipt,
            observation_revision,
            cause,
            reason,
            ..
        } => {
            let local_git_observation = receipt.output_digest.is_none()
                && receipt.remote_audit_ref.is_none()
                && !receipt.remote_audit_unavailable;
            let local_ref_receipt = local_git_observation
                && matches!(
                    source.resource_refs.as_slice(),
                    [NormalizedResourceRef::GitRef { repo, ref_name }]
                        if repo.is_absolute() && is_worktree_branch_ref(ref_name)
                );
            let local_preparation_receipt = local_git_observation
                && source.verb == PREPARE_INTEGRATION_WORKTREE_VERB
                && source.lineage_fence.fence == Fence::ZERO
                && matches!(
                    source.resource_refs.as_slice(),
                    [NormalizedResourceRef::Path(repo), NormalizedResourceRef::Path(worktree)]
                        if repo.is_absolute() && worktree.is_absolute() && !worktree.starts_with(repo)
                );
            let retained_reason = match (source.effects_class, receipt.state, reason.as_deref()) {
                (EffectsClass::GitLocalWrite, ActionState::OutcomeUnknown, _) => {
                    if !local_ref_receipt && !local_preparation_receipt {
                        return Err(BrokerJournalError);
                    }
                    // The executor's reason for an unknown result is transient.
                    None
                }
                (EffectsClass::GitLocalWrite, ActionState::ObservedFailure, Some(reason))
                    if local_ref_receipt
                        && source.verb == "git.update_ref"
                        && source.lineage_fence.fence != Fence::ZERO
                        && reason == ReasonCode::TargetMoved.as_str() =>
                {
                    Some(ReasonCode::TargetMoved.as_str().to_owned())
                }
                (EffectsClass::GitLocalWrite, ActionState::ObservedFailure, Some(reason))
                    if local_preparation_receipt
                        && reason == ReasonCode::PolicyRefused.as_str() =>
                {
                    Some(ReasonCode::PolicyRefused.as_str().to_owned())
                }
                (
                    EffectsClass::ModelDispatch,
                    ActionState::ObservedFailure | ActionState::OutcomeUnknown,
                    _,
                ) if source.subject.kind() == SubjectKind::Invocation
                    && matches!(
                        source.verb.as_str(),
                        "model.ollama.chat" | "model.conversation.remote"
                    ) =>
                {
                    None
                }
                (_, _, None) => None,
                _ => return Err(BrokerJournalError),
            };
            if !matches!(cause, ObservationCause::Execution)
                || receipt.action_id != intent.action_id
                || receipt.evaluation_id != evaluation.evaluation_id
            {
                return Err(BrokerJournalError);
            }
            BrokerPhase::Observation {
                action_id: intent.action_id,
                intent_digest: intent.intent_digest,
                receipt: self::receipt(receipt),
                observation_revision: *observation_revision,
                cause: BrokerObservationCause::Execution,
                reason: retained_reason,
            }
        }
    };
    Ok((
        BrokerEvaluation {
            evaluation_id: evaluation.evaluation_id,
            previous_evaluation_id: evaluation.previous_evaluation_id,
        },
        intent,
        phase,
    ))
}

fn commit_journal_phase(
    store: &UnleashStore,
    request: BrokerPhaseRequest,
    terminal_slot: Option<&TerminalLaunchObservationSlot>,
    control_slot: Option<&TerminalControlObservationSlot>,
    input_slot: Option<&TerminalInputObservationSlot>,
    renewal_slot: Option<&TerminalRenewalObservationSlot>,
    release_slot: Option<&TerminalReleaseObservationSlot>,
) -> Result<unleash_store::BrokerPhaseCommit, BrokerJournalError> {
    let phase_name = match &request.phase {
        BrokerPhase::Authorizing { .. } => "authorizing",
        BrokerPhase::Authorization { .. } => "authorization",
        BrokerPhase::Dispatch { .. } => "dispatch",
        BrokerPhase::Observation { .. } => "observation",
    };
    let successful_observation = matches!(
        &request.phase,
        BrokerPhase::Observation { receipt, .. }
            if receipt.state == unleash_domain::ActionState::ObservedSuccess
    );
    let (terminal_observation, control_observation, input_observation, renewal_observation) =
        if successful_observation {
            // Keep the exact proof after precommit errors or a lost ACK.
            // Re-appending the observation never invokes the executor.
            let terminal = terminal_slot.and_then(|slot| slot.lock().ok()?.clone());
            let control = control_slot.and_then(|slot| slot.lock().ok()?.clone());
            let input = input_slot.and_then(|slot| slot.lock().ok()?.clone());
            let renewal = renewal_slot.and_then(|slot| slot.lock().ok()?.clone());
            (terminal, control, input, renewal)
        } else {
            (None, None, None, None)
        };
    let release_observation = if successful_observation {
        release_slot.and_then(|slot| slot.lock().ok()?.clone())
    } else {
        None
    };
    let committed = if let Some(observation) = release_observation {
        store.commit_terminal_release_observation(observation, request)
    } else if let Some(observation) = renewal_observation {
        store.commit_terminal_renewal_observation(observation, request)
    } else if let Some(observation) = input_observation {
        store.commit_terminal_input_observation(observation, request)
    } else if let Some(observation) = control_observation {
        store.commit_terminal_control_observation(observation, request)
    } else if let Some(observation) = terminal_observation {
        store.commit_terminal_launch_observation(observation, request)
    } else {
        store.commit_broker_phase(request)
    };
    committed.map_err(|error| {
        tracing::warn!(
            broker_phase = phase_name,
            code = %error.error_code(),
            reason = ?error.reason_code(),
            "Broker durable phase refused"
        );
        BrokerJournalError
    })
}

impl BrokerJournalPort for SqliteBrokerJournal {
    fn revocation_epoch(&self) -> BoxFuture<'_, Result<u64, BrokerJournalError>> {
        Box::pin(async move {
            let activity = match &self.runtime {
                Some(runtime) => Some(
                    runtime
                        .upgrade()
                        .ok_or(BrokerJournalError)?
                        .broker_activity
                        .admit()
                        .ok_or(BrokerJournalError)?,
                ),
                None => None,
            };
            let store = Arc::clone(&self.store);
            let sync_bump = self.sync_epoch_bump.load(Ordering::SeqCst);
            tokio::task::spawn_blocking(move || {
                let _activity = activity;
                let gov = store
                    .read_broker_governance_state(&[], None)
                    .map_err(|_| BrokerJournalError)?;
                Ok(gov.revocation_epoch.saturating_add(sync_bump))
            })
            .await
            .map_err(|_| BrokerJournalError)?
        })
    }

    fn read_governance_state<'a>(
        &'a self,
        subject_keys: &'a [String],
        project_id: Option<ProjectId>,
    ) -> BoxFuture<'a, Result<SharedGovernanceSnapshot, BrokerJournalError>> {
        Box::pin(async move {
            let activity = match &self.runtime {
                Some(runtime) => Some(
                    runtime
                        .upgrade()
                        .ok_or(BrokerJournalError)?
                        .broker_activity
                        .admit()
                        .ok_or(BrokerJournalError)?,
                ),
                None => None,
            };
            let store = Arc::clone(&self.store);
            let keys = subject_keys.to_vec();
            let sync_bump = self.sync_epoch_bump.load(Ordering::SeqCst);
            tokio::task::spawn_blocking(move || {
                let _activity = activity;
                let state = store
                    .read_broker_governance_state(&keys, project_id)
                    .map_err(|_| BrokerJournalError)?;
                let blocked_subject =
                    state
                        .blocked_subject
                        .and_then(|(key, status, reason)| match status {
                            SubjectStatus::Revoked => {
                                Some((key, SharedSubjectGovernanceStatus::Revoked { reason }))
                            }
                            SubjectStatus::Suspended => {
                                Some((key, SharedSubjectGovernanceStatus::Suspended { reason }))
                            }
                            SubjectStatus::Active => None,
                        });
                Ok(SharedGovernanceSnapshot {
                    revocation_epoch: state.revocation_epoch.saturating_add(sync_bump),
                    blocked_subject,
                })
            })
            .await
            .map_err(|_| BrokerJournalError)?
        })
    }

    fn record_subject_governance<'a>(
        &'a self,
        actor_id: &'a str,
        subject_key: &'a str,
        project_id: Option<ProjectId>,
        status: SharedSubjectGovernanceStatus,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async move {
            let activity = match &self.runtime {
                Some(runtime) => Some(
                    runtime
                        .upgrade()
                        .ok_or(BrokerJournalError)?
                        .broker_activity
                        .admit()
                        .ok_or(BrokerJournalError)?,
                ),
                None => None,
            };
            let store = Arc::clone(&self.store);
            let actor = actor_id.to_owned();
            let key = subject_key.to_owned();
            let (sql_status, reason) = match status {
                SharedSubjectGovernanceStatus::Active => {
                    (SubjectStatus::Active, String::from("resumed by broker"))
                }
                SharedSubjectGovernanceStatus::Suspended { reason } => {
                    (SubjectStatus::Suspended, reason)
                }
                SharedSubjectGovernanceStatus::Revoked { reason } => {
                    (SubjectStatus::Revoked, reason)
                }
            };
            tokio::task::spawn_blocking(move || {
                let _activity = activity;
                store
                    .record_broker_subject_governance(&actor, &key, project_id, sql_status, &reason)
                    .map(|_| ())
                    .map_err(|_| BrokerJournalError)
            })
            .await
            .map_err(|_| BrokerJournalError)?
        })
    }

    fn bump_governance_epoch_sync(&self) {
        self.sync_epoch_bump.fetch_add(1, Ordering::SeqCst);
    }

    fn load_pending_authorization(
        &self,
        action_id: ActionId,
    ) -> BoxFuture<'_, Result<Option<PendingAuthorization>, BrokerJournalError>> {
        Box::pin(async move {
            let (activity, authority) = if let Some(runtime) = &self.runtime {
                let runtime = runtime.upgrade().ok_or(BrokerJournalError)?;
                let activity = runtime.broker_activity.admit().ok_or(BrokerJournalError)?;
                (
                    Some(activity),
                    Some((runtime.authority_generation, runtime.daemon_epoch)),
                )
            } else {
                (None, None)
            };
            let store = Arc::clone(&self.store);
            tokio::task::spawn_blocking(move || {
                let _activity = activity;
                let Some((evaluation, stored)) = store
                    .read_pending_broker_authorization(action_id)
                    .map_err(|_| BrokerJournalError)?
                else {
                    return Ok(None);
                };
                let fence = stored.lineage_fence;
                if authority.is_some_and(|id| id != (fence.authority_generation, fence.epoch)) {
                    return Err(BrokerJournalError);
                }
                let manifest = serde_json::Value::Object(stored.manifest);
                let intent = serde_json::from_value(manifest).map_err(|_| BrokerJournalError)?;
                let digest = canonical_sha256(&intent).map_err(|_| BrokerJournalError)?;
                if digest != stored.intent_digest {
                    return Err(BrokerJournalError);
                }
                Ok(Some(PendingAuthorization {
                    evaluation: AuthorizationEvaluation {
                        evaluation_id: evaluation.evaluation_id,
                        previous_evaluation_id: evaluation.previous_evaluation_id,
                    },
                    intent,
                }))
            })
            .await
            .map_err(|_| BrokerJournalError)?
        })
    }

    fn append<'a>(
        &'a self,
        entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async move {
            let (evaluation, intent, phase) = self.project_entry(entry)?;
            let store = Arc::clone(&self.store);
            let runtime = self.runtime.clone();
            let terminal_slot = self.terminal_observation.clone();
            let control_slot = self.terminal_control_observation.clone();
            let input_slot = self.terminal_input_observation.clone();
            let renewal_slot = self.terminal_renewal_observation.clone();
            let release_slot = self.terminal_release_observation.clone();
            let activity = match &runtime {
                Some(runtime) => Some(Arc::new(
                    runtime
                        .upgrade()
                        .ok_or(BrokerJournalError)?
                        .broker_activity
                        .admit()
                        .ok_or(BrokerJournalError)?,
                )),
                None => None,
            };
            // L'opération détachée poursuit aussi la publication si son appelant
            // est annulé après mise en file du writer.
            tokio::spawn(async move {
                let worker_activity = activity.clone();
                let activity_guard = activity;
                let action_id = intent.action_id;
                let recovery_store = Arc::clone(&store);
                let result = tokio::task::spawn_blocking(move || {
                    let _worker_activity = worker_activity;
                    let dispatch = matches!(phase, BrokerPhase::Dispatch { .. });
                    let expected_revision = store
                        .inspect_broker_action(intent.action_id)
                        .map_err(|_| BrokerJournalError)?
                        .map_or(Revision::INITIAL, |snapshot| snapshot.revision);
                    let request = BrokerPhaseRequest {
                        authority_generation: intent.lineage_fence.authority_generation,
                        expected_revision,
                        evaluation,
                        phase,
                    };
                    let commit = commit_journal_phase(
                        &store,
                        request,
                        terminal_slot.as_deref(),
                        control_slot.as_deref(),
                        input_slot.as_deref(),
                        renewal_slot.as_deref(),
                        release_slot.as_deref(),
                    )?;
                    Ok::<_, BrokerJournalError>((commit, dispatch, intent.action_id))
                })
                .await;
                let Ok(Ok((commit, dispatch, action_id))) = result else {
                    // Une erreur peut suivre un commit. La lecture ne confirme
                    // pas la phase demandée : elle permet seulement de publier
                    // un curseur effectivement engagé, puis l'erreur demeure.
                    if let Some(runtime) = runtime.and_then(|runtime| runtime.upgrade()) {
                        let recovery_activity = activity_guard.clone();
                        let snapshot = tokio::task::spawn_blocking(move || {
                            let _recovery_activity = recovery_activity;
                            recovery_store.inspect_broker_action(action_id)
                        })
                        .await;
                        if let Ok(Ok(Some(snapshot))) = snapshot
                            && snapshot.last_event_cursor.stream_id == runtime.stream_id
                        {
                            publish_committed_events_ordered(
                                &runtime,
                                snapshot.last_event_cursor.stream_id,
                                snapshot.last_event_cursor.sequence.as_u64(),
                                1,
                                &[],
                            )
                            .await;
                        }
                    }
                    return Err(BrokerJournalError);
                };
                if commit.action_id != action_id {
                    return Err(BrokerJournalError);
                }
                if let Some(runtime) = runtime {
                    let Some(runtime) = runtime.upgrade() else {
                        return Err(BrokerJournalError);
                    };
                    if commit.event_cursor.stream_id != runtime.stream_id {
                        return Err(BrokerJournalError);
                    }
                    publish_committed_events_ordered(
                        &runtime,
                        commit.event_cursor.stream_id,
                        commit.event_cursor.sequence.as_u64(),
                        1,
                        &[],
                    )
                    .await;
                }
                if dispatch && commit.replayed {
                    return Err(BrokerJournalError);
                }
                Ok(())
            })
            .await
            .map_err(|_| BrokerJournalError)?
        })
    }
}

fn project_terminal(
    entry: &BrokerJournalEntry,
) -> Result<(BrokerEvaluation, BrokerIntent, BrokerPhase), BrokerJournalError> {
    if let BrokerJournalEntry::Observation {
        intent,
        receipt,
        cause: ObservationCause::Execution,
        ..
    } = entry
        && (intent.verb == unleash_store::TERMINAL_ALLOCATION_VERB
            || intent.verb == unleash_store::terminal_allocations::TERMINAL_CONTROL_VERB
            || intent.verb
                == unleash_store::terminal_allocations::terminal_input_types::TERMINAL_INPUT_VERB
            || intent.verb
                == unleash_store::terminal_allocations::terminal_renewal_types::TERMINAL_RENEWAL_VERB
            || intent.verb
                == unleash_store::terminal_allocations::terminal_renewal_types::TERMINAL_RESIZE_VERB
            || intent.verb
                == unleash_store::terminal_allocations::terminal_release_types::TERMINAL_RELEASE_VERB)
        && matches!(
            &intent.resource_refs[..],
            [unleash_action_broker::NormalizedResourceRef::Terminal(_)]
        )
        && (receipt.state == unleash_domain::ActionState::OutcomeUnknown
            || (receipt.state == unleash_domain::ActionState::ObservedFailure
                && produces_certain_refusal(&intent.verb)))
        && receipt.output_digest.is_none()
        && receipt.remote_audit_ref.is_none()
    {
        // A local executor failure proves only that the dispatch has an unknown
        // outcome, or was refused before the permit was consumed (REQ-TERM-003). Keep
        // its exact receipt, never copy untrusted executor text, and never use
        // this projection to qualify OS facts or success.
        let mut safe = entry.clone();
        if let BrokerJournalEntry::Observation { reason, .. } = &mut safe {
            *reason = None;
        }
        return project(&safe);
    }
    project(entry)
}

/// Exécuteurs de terminal qui classent un échec survenu avant consommation du permis comme un
/// refus certain (`ObservedFailure`). Aucun exécuteur de renouvellement ou de redimensionnement
/// n'en produit : le magasin refuse ce refus sans preuve typée, le journal ne le projette donc pas.
fn produces_certain_refusal(verb: &str) -> bool {
    verb == unleash_store::TERMINAL_ALLOCATION_VERB
        || verb == unleash_store::terminal_allocations::TERMINAL_CONTROL_VERB
        || verb == unleash_store::terminal_allocations::terminal_input_types::TERMINAL_INPUT_VERB
        || verb
            == unleash_store::terminal_allocations::terminal_release_types::TERMINAL_RELEASE_VERB
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use unleash_action_broker::{
        ActionProvenance, ActionSubject, AuthorizationEvaluation, EffectsClass, ExternalSourceKind,
        GuardDecisionRef, IsolationRequirements, TrustLevel,
    };
    use unleash_domain::{
        ActionId, ActorId, ApprovalScopeId, AuthorityGeneration, AuthorizationEvaluationId,
        DaemonEpoch, Fence, LineageFence, ReconcileStrategy, SecretRef, TimestampMs,
    };

    pub(super) fn fixture() -> (AuthorizationEvaluation, ActionIntent) {
        let principal = ActorId::new("p-sys").unwrap();
        let receipt = ReceiptId::from_u128(10);
        let intent = ActionIntent {
            action_id: ActionId::from_u128(11),
            subject: ActionSubject::new_control_plane(principal, format!("receipt:{receipt}"))
                .unwrap(),
            project_id: None,
            verb: "http.post".into(),
            resource_refs: Vec::new(),
            payload_digest: canonical_sha256(&serde_json::json!({"key":"value"})).unwrap(),
            reconcile_strategy: ReconcileStrategy::ObserveThenDecide,
            effects_class: EffectsClass::NetworkEgress,
            scope_revision: Revision::new(1),
            policy_revision: Revision::INITIAL,
            lineage_fence: LineageFence::new(
                AuthorityGeneration::from_uuid(uuid::Uuid::from_u128(12)),
                DaemonEpoch::INITIAL,
                Fence::ZERO,
            ),
            action_deadline: TimestampMs::new(42_000),
            isolation_requirements: IsolationRequirements::standard_unconfined(),
            secret_refs: Vec::new(),
            provenance: ActionProvenance::EngineInternal,
        };
        (
            AuthorizationEvaluation {
                evaluation_id: AuthorizationEvaluationId::from_u128(13),
                previous_evaluation_id: None,
            },
            intent,
        )
    }

    #[test]
    fn exact_manifest_and_cause_are_projected_without_inventing_authority() {
        let (evaluation, intent) = fixture();
        let (_, stored, phase) = project(&BrokerJournalEntry::Authorizing {
            evaluation,
            intent: intent.clone(),
        })
        .unwrap();
        assert_eq!(
            stored.manifest,
            serde_json::to_value(&intent)
                .unwrap()
                .as_object()
                .unwrap()
                .clone()
        );
        assert_eq!(stored.intent_digest, canonical_sha256(&intent).unwrap());
        assert_ne!(stored.intent_digest, stored.payload_digest);
        assert!(
            matches!(stored.cause, BrokerCause::CommandReceipt { receipt_id } if receipt_id == ReceiptId::from_u128(10))
        );
        assert!(matches!(phase, BrokerPhase::Authorizing { .. }));

        let (_, mut bad) = fixture();
        bad.subject =
            ActionSubject::new_control_plane(ActorId::new("p-sys").unwrap(), "receipt:bad".into())
                .unwrap();
        assert!(intention(&bad).is_err());

        let (_, mut external) = fixture();
        external.provenance = ActionProvenance::ExternalSource {
            source_kind: ExternalSourceKind::ModelProposal,
            source_label: "untrusted".into(),
            trust_level: TrustLevel::UntrustedExternal,
        };
        assert!(intention(&external).is_err());
        let (_, mut secret) = fixture();
        secret
            .secret_refs
            .push(SecretRef::new("unattested-reference").unwrap());
        assert!(intention(&secret).is_err());
    }

    #[test]
    fn terminal_unknown_projection_keeps_receipt_and_omits_executor_text() {
        let (evaluation, mut intent) = fixture();
        intent.verb = unleash_store::TERMINAL_ALLOCATION_VERB.into();
        intent.effects_class = unleash_action_broker::EffectsClass::ProcessExec;
        intent.resource_refs = vec![unleash_action_broker::NormalizedResourceRef::Terminal(
            unleash_domain::TerminalId::from_u128(99),
        )];
        let receipt = unleash_action_broker::ActionReceipt {
            evaluation_id: evaluation.evaluation_id,
            action_id: intent.action_id,
            dispatch_id: unleash_domain::DispatchId::from_u128(100),
            decision_ref: GuardDecisionRef::new("terminal-local-decision").unwrap(),
            state: unleash_domain::ActionState::OutcomeUnknown,
            output_digest: None,
            enforcement_refs: vec![],
            remote_audit_ref: None,
            remote_audit_unavailable: false,
            observed_at_ms: TimestampMs::new(1234),
        };
        let entry = BrokerJournalEntry::Observation {
            evaluation,
            intent,
            receipt: receipt.clone(),
            observation_revision: Revision::new(1),
            cause: ObservationCause::Execution,
            reason: Some("EXECUTOR-TEXT-MUST-NOT-PERSIST".into()),
        };
        assert!(
            project(&entry).is_err(),
            "generic projection remains closed"
        );
        let (_, _, phase) = project_terminal(&entry)
            .expect("terminal unknown is a durable fact even without an OS proof");
        let expected = super::receipt(&receipt);
        assert!(
            matches!(&phase,BrokerPhase::Observation {receipt,reason:None,..} if receipt==&expected)
        );
        assert!(
            !serde_json::to_string(&phase)
                .unwrap()
                .contains("EXECUTOR-TEXT")
        );
        let mut forged = entry;
        if let BrokerJournalEntry::Observation { receipt, .. } = &mut forged {
            receipt.state = unleash_domain::ActionState::ObservedSuccess;
        }
        assert!(
            project_terminal(&forged).is_err(),
            "reason omission cannot qualify success"
        );
    }

    // REQ-TERM-003 : un refus certain avant tout envoi à l'hôte est un échec observé durable,
    // sans preuve OS ; sa cause, texte d'exécuteur, n'est jamais recopiée.
    #[test]
    fn terminal_refusal_projection_keeps_receipt_and_omits_executor_text() {
        let (evaluation, mut intent) = fixture();
        intent.verb = unleash_store::TERMINAL_ALLOCATION_VERB.into();
        intent.effects_class = unleash_action_broker::EffectsClass::ProcessExec;
        intent.resource_refs = vec![unleash_action_broker::NormalizedResourceRef::Terminal(
            unleash_domain::TerminalId::from_u128(99),
        )];
        let receipt = unleash_action_broker::ActionReceipt {
            evaluation_id: evaluation.evaluation_id,
            action_id: intent.action_id,
            dispatch_id: unleash_domain::DispatchId::from_u128(100),
            decision_ref: GuardDecisionRef::new("terminal-local-decision").unwrap(),
            state: unleash_domain::ActionState::ObservedFailure,
            output_digest: None,
            enforcement_refs: vec![],
            remote_audit_ref: None,
            remote_audit_unavailable: false,
            observed_at_ms: TimestampMs::new(1234),
        };
        let entry = BrokerJournalEntry::Observation {
            evaluation,
            intent,
            receipt: receipt.clone(),
            observation_revision: Revision::new(1),
            cause: ObservationCause::Execution,
            reason: Some("EXECUTOR-TEXT-MUST-NOT-PERSIST".into()),
        };
        assert!(
            project(&entry).is_err(),
            "generic projection remains closed"
        );
        let (_, _, phase) = project_terminal(&entry).expect(
            "a certain refusal before any host dispatch is a durable fact without an OS proof",
        );
        let expected = super::receipt(&receipt);
        assert!(
            matches!(&phase,BrokerPhase::Observation {receipt,reason:None,..}
                if receipt==&expected && receipt.state==unleash_domain::ActionState::ObservedFailure)
        );
        assert!(
            !serde_json::to_string(&phase)
                .unwrap()
                .contains("EXECUTOR-TEXT")
        );
        let mut with_digest = entry.clone();
        if let BrokerJournalEntry::Observation { receipt, .. } = &mut with_digest {
            receipt.output_digest = Some(unleash_domain::Sha256Digest::from_bytes(b"unproven"));
        }
        assert!(
            project_terminal(&with_digest).is_err(),
            "a refusal claims no observation digest"
        );
        // Aucun exécuteur de renouvellement ne produit de refus certain, et le magasin le refuse
        // sans preuve typée : le journal ne le projette pas.
        let mut renewal = entry;
        if let BrokerJournalEntry::Observation { intent, .. } = &mut renewal {
            intent.verb =
                unleash_store::terminal_allocations::terminal_renewal_types::TERMINAL_RENEWAL_VERB
                    .into();
        }
        assert!(
            project_terminal(&renewal).is_err(),
            "a renewal refusal is never projected without a typed proof"
        );
    }

    #[test]
    fn git_unknown_projection_checks_target_receipt_and_execution_cause() {
        let (evaluation, mut intent) = fixture();
        intent.verb = "git.update_ref".into();
        intent.effects_class = EffectsClass::GitLocalWrite;
        let target = NormalizedResourceRef::GitRef {
            repo: "/synthetic-repository".into(),
            ref_name: "refs/heads/integration-fixture".into(),
        };
        intent.resource_refs = vec![target.clone()];
        let receipt = unleash_action_broker::ActionReceipt {
            evaluation_id: evaluation.evaluation_id,
            action_id: intent.action_id,
            dispatch_id: unleash_domain::DispatchId::from_u128(100),
            decision_ref: GuardDecisionRef::new("git-local-decision").unwrap(),
            state: ActionState::OutcomeUnknown,
            output_digest: None,
            enforcement_refs: vec![],
            remote_audit_ref: None,
            remote_audit_unavailable: false,
            observed_at_ms: TimestampMs::new(1234),
        };
        let observation = |intent, receipt, cause, reason| BrokerJournalEntry::Observation {
            evaluation: evaluation.clone(),
            intent,
            receipt,
            observation_revision: Revision::new(1),
            cause,
            reason,
        };
        let execution = |intent, receipt| {
            observation(
                intent,
                receipt,
                ObservationCause::Execution,
                Some("EXECUTOR-TEXT-MUST-NOT-PERSIST".into()),
            )
        };
        let (_, _, phase) = project(&execution(intent.clone(), receipt.clone())).unwrap();
        let expected = super::receipt(&receipt);
        assert!(matches!(
            phase,
            BrokerPhase::Observation { receipt, reason: None, .. } if receipt == expected
        ));

        for invalid in [
            unleash_action_broker::ActionReceipt {
                state: ActionState::ObservedSuccess,
                ..receipt.clone()
            },
            unleash_action_broker::ActionReceipt {
                output_digest: Some(intent.payload_digest),
                ..receipt.clone()
            },
            unleash_action_broker::ActionReceipt {
                remote_audit_ref: Some("synthetic-audit".into()),
                ..receipt.clone()
            },
            unleash_action_broker::ActionReceipt {
                remote_audit_unavailable: true,
                ..receipt.clone()
            },
        ] {
            assert!(project(&execution(intent.clone(), invalid)).is_err());
        }
        assert!(
            project(&observation(
                intent.clone(),
                receipt.clone(),
                ObservationCause::Reconciliation { evidence_ref: None },
                None,
            ))
            .is_err()
        );
        let mut remote_effect = intent.clone();
        remote_effect.effects_class = EffectsClass::GitRemote;
        assert!(project(&execution(remote_effect, receipt.clone())).is_err());
        for invalid_targets in [
            vec![NormalizedResourceRef::GitRef {
                repo: "/synthetic-repository".into(),
                ref_name: "refs/tags/fixture".into(),
            }],
            vec![target.clone(), target],
        ] {
            intent.resource_refs = invalid_targets;
            let entry = observation(
                intent.clone(),
                receipt.clone(),
                ObservationCause::Execution,
                None,
            );
            assert!(project(&entry).is_err());
        }
    }

    // T-F010-006 / REQ-GIT-006
    #[test]
    fn git_target_moved_requires_the_exact_git_ref_observation() {
        const TARGET_MOVED: &str = "TARGET_MOVED";
        let (evaluation, mut intent) = fixture();
        intent.verb = "git.update_ref".into();
        intent.effects_class = EffectsClass::GitLocalWrite;
        intent.lineage_fence.fence = Fence::new(1);
        intent.resource_refs = vec![NormalizedResourceRef::GitRef {
            repo: "/synthetic-repository".into(),
            ref_name: "refs/heads/integration-fixture".into(),
        }];
        let receipt = unleash_action_broker::ActionReceipt {
            evaluation_id: evaluation.evaluation_id,
            action_id: intent.action_id,
            dispatch_id: unleash_domain::DispatchId::from_u128(100),
            decision_ref: GuardDecisionRef::new("git-local-decision").unwrap(),
            state: ActionState::ObservedFailure,
            output_digest: None,
            enforcement_refs: Vec::new(),
            remote_audit_ref: None,
            remote_audit_unavailable: false,
            observed_at_ms: TimestampMs::new(1234),
        };
        let observation = |intent, reason: &str| BrokerJournalEntry::Observation {
            evaluation: evaluation.clone(),
            intent,
            receipt: receipt.clone(),
            observation_revision: Revision::new(1),
            cause: ObservationCause::Execution,
            reason: Some(reason.into()),
        };
        let (_, _, phase) = project(&observation(intent.clone(), TARGET_MOVED)).unwrap();
        let BrokerPhase::Observation {
            receipt: stored,
            reason,
            ..
        } = phase
        else {
            panic!("a Git refusal observation is expected");
        };
        assert!(
            stored == super::receipt(&receipt),
            "the projection must preserve the complete Git refusal receipt"
        );
        assert_eq!(reason.as_deref(), Some(TARGET_MOVED));

        assert!(project(&observation(intent.clone(), "free-form Git error")).is_err());

        let mut wrong_verb = intent.clone();
        wrong_verb.verb = "git.commit".into();
        assert!(project(&observation(wrong_verb, TARGET_MOVED)).is_err());

        intent.lineage_fence.fence = Fence::ZERO;
        assert!(project(&observation(intent, TARGET_MOVED)).is_err());
    }

    #[test]
    fn failure_projection_omits_untrusted_text_and_unqualified_retry() {
        let (evaluation, intent) = fixture();
        let entry = BrokerJournalEntry::Authorization {
            evaluation: evaluation.clone(),
            cause: AuthorizationCause::Evaluation,
            intent: intent.clone(),
            retry_not_before_ms: None,
            outcome: Err(ActionBrokerError::PolicyDenied {
                reason: "SECRET-CANARY".into(),
                limiting_authorities: vec!["SECRET-CANARY".into()],
            }),
        };
        let (_, _, phase) = project(&entry).unwrap();
        let json = serde_json::to_string(&phase).unwrap();
        assert!(!json.contains("SECRET-CANARY"));
        assert!(matches!(
            phase,
            BrokerPhase::Authorization {
                outcome: BrokerAuthorizationOutcome::Failed { .. },
                ..
            }
        ));
        let unavailable = BrokerJournalEntry::Authorization {
            evaluation: evaluation.clone(),
            cause: AuthorizationCause::Evaluation,
            intent: intent.clone(),
            retry_not_before_ms: None,
            outcome: Err(ActionBrokerError::GuardUnavailable {
                reason: "SECRET-CANARY".into(),
            }),
        };
        assert!(project(&unavailable).is_err());
        let deadline = TimestampMs::new(12345);
        let with_backoff = BrokerJournalEntry::Authorization {
            evaluation,
            cause: AuthorizationCause::Evaluation,
            intent,
            retry_not_before_ms: Some(deadline),
            outcome: Err(ActionBrokerError::GuardUnavailable {
                reason: "SECRET-CANARY".into(),
            }),
        };
        let (_, _, phase) = project(&with_backoff).unwrap();
        assert!(matches!(phase, BrokerPhase::Authorization {
            outcome: BrokerAuthorizationOutcome::Failed { failure }, ..
        } if failure.retry_not_before_ms == Some(deadline)));
    }

    #[test]
    fn approval_cannot_replace_a_mismatched_evaluation() {
        let (evaluation, intent) = fixture();
        let entry = BrokerJournalEntry::Authorization {
            evaluation,
            cause: AuthorizationCause::Evaluation,
            retry_not_before_ms: None,
            outcome: Ok(AuthorizationOutcome::ApprovalRequired {
                evaluation_id: AuthorizationEvaluationId::from_u128(99),
                action_id: intent.action_id,
                approval_scope: ApprovalScopeId::from_u128(100),
                decision_ref: GuardDecisionRef::new("local-decision").unwrap(),
                approval_digest: None,
                expires_at_ms: None,
                revision: Revision::new(1),
            }),
            intent,
        };
        assert!(project(&entry).is_err());
    }
}
