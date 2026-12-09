// SPDX-License-Identifier: Apache-2.0
//! Durable boundary implemented by the daemon/store adapter; this crate never owns `SQLite`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use unleash_domain::{
    ActionId, ActorId, ApprovalScopeId, AuthorizationEvaluationId, DispatchId, LineageFence,
    ProjectId, ReceiptId, Revision, Sha256Digest, TimestampMs,
};

use crate::{
    ActionBrokerError, ActionIntent, ActionReceipt, AuthorizationDecision, AuthorizationOutcome,
    BoxFuture,
};

/// Stable identity of one authorization evaluation, allocated before its first durable append.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorizationEvaluation {
    /// Durable local identity allocated before the first journal append.
    pub evaluation_id: AuthorizationEvaluationId,
    /// Previous evaluation of this action, only after its durable retryable result and backoff.
    pub previous_evaluation_id: Option<AuthorizationEvaluationId>,
}

/// Exact intention and evaluation from a durable `Authorizing` phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAuthorization {
    /// Identity of the still-pending evaluation.
    pub evaluation: AuthorizationEvaluation,
    /// Complete intention recorded for that evaluation, including its subject.
    pub intent: ActionIntent,
}

/// Cause of an authorization record; a human resolution never overwrites the evaluation result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuthorizationCause {
    /// Result of this local/Guard/cache evaluation.
    Evaluation,
    /// A committed human decision, to be verified against the exact receipt by the adapter.
    HumanApproval {
        /// Resolved deciding actor.
        actor_id: ActorId,
        /// Existing durable decision receipt; the broker never fabricates it.
        decision_receipt_id: ReceiptId,
        /// Canonical command digest recorded with that receipt, not a provider hash.
        decision_command_digest: Sha256Digest,
        /// Exact approved scope.
        approval_scope: ApprovalScopeId,
    },
}

/// Source of an observation; optional references are supplied evidence, not an assertion of verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ObservationCause {
    /// Executor observation; no separate evidence reference was supplied.
    Execution,
    /// Explicit reconciliation; `None` states that no evidence reference was supplied.
    Reconciliation {
        /// Actual evidence reference checked by the adapter, if present.
        evidence_ref: Option<String>,
    },
    /// External receipt bound to an existing dispatch and fence.
    ExternalReceipt {
        /// Actual evidence reference checked by the adapter, if present.
        evidence_ref: Option<String>,
    },
}

/// Durable phase, correlated to a stable evaluation and immutable exact replay payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerJournalEntry {
    /// Persist the exact intention before authorization starts.
    Authorizing {
        /// Identity and retry predecessor.
        evaluation: AuthorizationEvaluation,
        /// Proposed action and lineage.
        intent: ActionIntent,
    },
    /// Persist a decision, refusal or temporary unavailability; Allow never means success.
    Authorization {
        /// Identity and retry predecessor.
        evaluation: AuthorizationEvaluation,
        /// Evaluation or separately attributed human decision.
        cause: AuthorizationCause,
        /// Exact intention.
        intent: ActionIntent,
        /// Actual authorization result, including its retry semantics.
        outcome: Result<AuthorizationOutcome, ActionBrokerError>,
        /// Stable UTC lower bound for a retryable unavailable result, allocated before append.
        /// `None` for every other result; monotonic backoff is also enforced after acknowledgement.
        retry_not_before_ms: Option<TimestampMs>,
    },
    /// Commit the dispatch marker before secrets or external I/O.
    Dispatch {
        /// Evaluation whose successful authorization is being used.
        evaluation: AuthorizationEvaluation,
        /// Exact intention.
        intent: ActionIntent,
        /// Revalidated decision.
        decision: AuthorizationDecision,
        /// Broker-assigned dispatch identity passed to the executor.
        dispatch_id: DispatchId,
        /// Current lineage/epoch/fence checked before this marker.
        fence: LineageFence,
    },
    /// Persist the observation before returning success or confirmed failure.
    Observation {
        /// Evaluation used by the existing dispatch.
        evaluation: AuthorizationEvaluation,
        /// Stable ordinal of this action's observations, allocated before append; distinct from SQL action revision.
        observation_revision: Revision,
        /// Explicit source, without raw executor/Guard text.
        cause: ObservationCause,
        /// Exact intention.
        intent: ActionIntent,
        /// Observed state and correlated dispatch.
        receipt: ActionReceipt,
        /// Sanitized failure/uncertainty detail, when present.
        reason: Option<String>,
    },
}

/// Failure to durably commit a broker phase. Details must already exclude secrets.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Broker journal unavailable")]
pub struct BrokerJournalError;

/// Shared revocation/suspension state tracked across brokers via the journal or durable store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedSubjectGovernanceStatus {
    /// Subject is active (suspension lifted or never suspended/revoked).
    Active,
    /// Subject is temporarily suspended.
    Suspended {
        /// Sanitized reason recorded for suspension.
        reason: String,
    },
    /// Subject is permanently revoked.
    Revoked {
        /// Sanitized reason recorded for revocation.
        reason: String,
    },
}

/// Snapshot of the shared governance epoch and active subject block status across brokers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SharedGovernanceSnapshot {
    /// Monotonically incremented counter bumped on any shared revocation, suspension, resume or policy update.
    pub revocation_epoch: u64,
    /// Blocking `(subject_key, status)` matching one of the queried canonical subject keys, if any.
    pub blocked_subject: Option<(String, SharedSubjectGovernanceStatus)>,
}

/// Store port. `Ok` means the phase and its causal event are durably committed atomically.
///
/// Implementations must reject stale fences/revisions and conflicting action/dispatch identities.
/// Authorizing, Authorization and Observation are idempotent for an exact repeated phase and
/// never silently replace a different payload. Evaluation results and receipt-bound human
/// resolutions are distinct causes; observations are keyed by evaluation, dispatch and ordinal.
/// The adapter verifies human receipt actor, command digest and scope, and any supplied evidence
/// reference before accepting a resolution. A cache source must have a durable authorization.
/// A new evaluation may follow only the latest known durable retryable result after backoff;
/// its predecessor belongs to the same action. In-memory absence after restart does not prove
/// absence in the ledger: recovery must load the durable evaluation or refuse a fresh one.
/// **Dispatch is an exception:** `Ok` grants the
/// caller permission to launch the effect, so it may acknowledge only a newly committed marker.
/// A marker already present, even with the same dispatch ID, must return `Err`; the action must
/// then be inspected/reconciled. An unknown commit result never permits a fresh dispatch ID or
/// another automatic launch.
/// They must not hold a `SQLite` transaction across network I/O. Cancellation may leave a committed
/// entry, so recovery must inspect the ledger before resuming any external effect.
pub trait BrokerJournalPort: Send + Sync {
    /// Load the exact current `Authorizing` phase for an action before evaluating it.
    ///
    /// An adapter opting into recovery must attest an accepted intention and its current
    /// evaluation, without a committed authorization result or dispatch. For such an adapter,
    /// `Ok(None)` means the action has no durable phase. The default declines recovery and
    /// leaves new evaluations subject to the existing checks on the first append.
    ///
    /// # Errors
    /// Return an error when the read fails or a known action cannot resume this phase. The
    /// broker will keep the action unevaluated and will not allocate another identity.
    fn load_pending_authorization(
        &self,
        _action_id: ActionId,
    ) -> BoxFuture<'_, Result<Option<PendingAuthorization>, BrokerJournalError>> {
        Box::pin(async { Ok(None) })
    }

    /// Return the current shared revocation/governance epoch across all brokers sharing this journal.
    fn revocation_epoch(&self) -> BoxFuture<'_, Result<u64, BrokerJournalError>> {
        Box::pin(async { Ok(0) })
    }

    /// Read both the shared revocation epoch and any active suspension/revocation for `subject_keys`.
    ///
    /// Brokers call this before consulting any cached `Allow` decision and before commit/dispatch
    /// so revocations committed through another broker invalidate caches immediately.
    fn read_governance_state<'a>(
        &'a self,
        _subject_keys: &'a [String],
        _project_id: Option<ProjectId>,
    ) -> BoxFuture<'a, Result<SharedGovernanceSnapshot, BrokerJournalError>> {
        Box::pin(async move {
            let revocation_epoch = self.revocation_epoch().await?;
            Ok(SharedGovernanceSnapshot {
                revocation_epoch,
                blocked_subject: None,
            })
        })
    }

    /// Record a subject suspension, resume or revocation in the shared journal and bump its epoch.
    fn record_subject_governance<'a>(
        &'a self,
        _actor_id: &'a str,
        _subject_key: &'a str,
        _project_id: Option<ProjectId>,
        _status: SharedSubjectGovernanceStatus,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async { Ok(()) })
    }

    /// Synchronously advance the shared governance epoch (used on policy/scope changes).
    fn bump_governance_epoch_sync(&self) {}

    /// Atomically persist the phase. An error prevents any following secret resolution/dispatch;
    /// an observation error after dispatch leaves an uncertain action for recovery.
    fn append<'a>(
        &'a self,
        entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>>;
}

/// Shared in-memory broker journal coordinating entries and governance/revocation epoch across brokers.
#[derive(Debug, Default)]
pub struct InMemoryBrokerJournal {
    revocation_epoch: AtomicU64,
    subjects: Mutex<BTreeMap<(Option<ProjectId>, String), SharedSubjectGovernanceStatus>>,
    entries: Mutex<Vec<BrokerJournalEntry>>,
}

impl InMemoryBrokerJournal {
    /// Construct an empty shared in-memory journal starting at epoch `0`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inspect the current governance/revocation epoch without blocking.
    #[must_use]
    pub fn revocation_epoch_now(&self) -> u64 {
        self.revocation_epoch.load(Ordering::SeqCst)
    }

    /// Return a cloned snapshot of all journal entries appended so far.
    #[must_use]
    pub fn entries(&self) -> Vec<BrokerJournalEntry> {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl BrokerJournalPort for InMemoryBrokerJournal {
    fn revocation_epoch(&self) -> BoxFuture<'_, Result<u64, BrokerJournalError>> {
        Box::pin(async move { Ok(self.revocation_epoch.load(Ordering::SeqCst)) })
    }

    fn read_governance_state<'a>(
        &'a self,
        subject_keys: &'a [String],
        project_id: Option<ProjectId>,
    ) -> BoxFuture<'a, Result<SharedGovernanceSnapshot, BrokerJournalError>> {
        Box::pin(async move {
            let epoch = self.revocation_epoch.load(Ordering::SeqCst);
            let subjects = self.subjects.lock().unwrap_or_else(PoisonError::into_inner);
            let mut suspended_match: Option<(String, SharedSubjectGovernanceStatus)> = None;

            for key in subject_keys {
                let global_status = subjects.get(&(None, key.clone()));
                let project_status =
                    project_id.and_then(|pid| subjects.get(&(Some(pid), key.clone())));
                for st in [global_status, project_status].into_iter().flatten() {
                    match st {
                        SharedSubjectGovernanceStatus::Revoked { .. } => {
                            return Ok(SharedGovernanceSnapshot {
                                revocation_epoch: epoch,
                                blocked_subject: Some((key.clone(), st.clone())),
                            });
                        }
                        SharedSubjectGovernanceStatus::Suspended { .. } => {
                            if suspended_match.is_none() {
                                suspended_match = Some((key.clone(), st.clone()));
                            }
                        }
                        SharedSubjectGovernanceStatus::Active => {}
                    }
                }
            }

            Ok(SharedGovernanceSnapshot {
                revocation_epoch: epoch,
                blocked_subject: suspended_match,
            })
        })
    }

    fn record_subject_governance<'a>(
        &'a self,
        _actor_id: &'a str,
        subject_key: &'a str,
        project_id: Option<ProjectId>,
        status: SharedSubjectGovernanceStatus,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async move {
            {
                let mut subjects = self.subjects.lock().unwrap_or_else(PoisonError::into_inner);
                let map_key = (project_id, subject_key.to_owned());
                if let Some(SharedSubjectGovernanceStatus::Revoked { .. }) = subjects.get(&map_key)
                    && !matches!(status, SharedSubjectGovernanceStatus::Revoked { .. })
                {
                    return Err(BrokerJournalError);
                }
                subjects.insert(map_key, status);
            }
            self.revocation_epoch.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }

    fn bump_governance_epoch_sync(&self) {
        self.revocation_epoch.fetch_add(1, Ordering::SeqCst);
    }

    fn append<'a>(
        &'a self,
        entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async move {
            self.entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(entry.clone());
            Ok(())
        })
    }
}

/// Explicitly non-durable journal for local tests only; cannot establish a persistence guarantee.
#[derive(Debug)]
pub(crate) struct TestMemoryJournal;

impl BrokerJournalPort for TestMemoryJournal {
    fn append<'a>(
        &'a self,
        _entry: &'a BrokerJournalEntry,
    ) -> BoxFuture<'a, Result<(), BrokerJournalError>> {
        Box::pin(async { Ok(()) })
    }
}
